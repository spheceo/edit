//! Stabilized feathered smooth fill (`SmoothRemover`).
//!
//! Pure-math, instant on CPU, zero neural model:
//! 1. Locks steady masks per subtitle span (with fade margin) and per static overlay.
//! 2. Expands the core mask with rounded corners (`expand`), then builds a cosine-feathered
//!    transition ring (`feather`) using an exact 2D Euclidean distance transform.
//! 3. Pre-blurs clean border pixels (`border_blur`) so single high-contrast twigs, curbs, or
//!    shadows crossing the mask edge can't streak across the hole.
//! 4. Erases masked pixels completely and fills from surrounding colors via a normalized
//!    pull-push area pyramid directly in NV12 `(Y, Cb, Cr)` — zero letter smudge.
//! 5. Stabilizes the filled colors across neighboring frames (`temporal_radius`) so handheld
//!    outdoor footage glides smoothly without boiling or flashing.

use std::collections::VecDeque;

use crate::mask::{touches, union, Rect};
use crate::remove::plan::SmoothOptions;
use crate::{Detection, Frame};

/// Seconds before/after a span's detected timestamps to hold the mask steady (catches fades).
const SPAN_MARGIN: f64 = 0.15;

/// Pure-math stabilized smooth-fill / texture-transfer remover for static overlays and timed spans.
#[derive(Clone, Debug)]
pub struct SmoothRemover {
    opts: SmoothOptions,
    /// When true, transfers real high-frequency surface texture from clean border pixels (Option 5).
    with_texture: bool,
    /// Static detections: `(bounding rect, local mask in that rect)`.
    statics: Vec<(Rect, Vec<bool>)>,
    /// Timed spans: `(start, end, padded steady rect)`, sorted by start.
    spans: Vec<(f64, f64, Rect)>,
    /// Causal temporal state for in-place `apply(&mut Frame)` calls.
    history: History,
}

/// What the frame before was filled with: `(rect, Y/Cb/Cr fill)` per region. Kept apart from the
/// remover so frames shared out between threads can hand one history on in frame order.
#[derive(Clone, Debug, Default)]
pub(crate) struct History {
    causal: Vec<(Rect, Vec<f32>)>,
    last_pts: Option<f64>,
}

impl SmoothRemover {
    /// Build a pure smooth-fill remover (no texture transfer) for `detections` at `(w, h)`.
    /// Returns `None` if `detections` is empty or `(w, h)` is zero.
    pub fn fit(
        frame_size: (usize, usize),
        detections: &[&Detection],
        opts: SmoothOptions,
    ) -> Option<Self> {
        Self::fit_mode(frame_size, detections, opts, false)
    }

    /// Build a texture-preserving remover (`Method::Texture`) for `detections` at `(w, h)`.
    /// Returns `None` if `detections` is empty or `(w, h)` is zero.
    pub fn fit_textured(
        frame_size: (usize, usize),
        detections: &[&Detection],
        opts: SmoothOptions,
    ) -> Option<Self> {
        Self::fit_mode(frame_size, detections, opts, true)
    }

    fn fit_mode(
        frame_size: (usize, usize),
        detections: &[&Detection],
        opts: SmoothOptions,
        with_texture: bool,
    ) -> Option<Self> {
        let (w, h) = frame_size;
        if w == 0 || h == 0 || detections.is_empty() {
            return None;
        }
        let mut statics = Vec::new();
        let mut spans = Vec::new();

        for &d in detections {
            if d.spans.is_empty() {
                if let Some(item) = static_mask(d, w, h) {
                    statics.push(item);
                }
            } else {
                collect_spans(d, w, h, &mut spans);
            }
        }
        if statics.is_empty() && spans.is_empty() {
            return None;
        }
        merge_concurrent_spans(&mut spans);
        spans.sort_by(|a, b| a.0.total_cmp(&b.0));

        Some(Self {
            opts,
            with_texture,
            statics,
            spans,
            history: History::default(),
        })
    }

    /// Options configured on this remover.
    pub fn options(&self) -> SmoothOptions {
        self.opts
    }

    /// Reset causal temporal state (e.g. after a seek or chunk jump).
    pub fn reset(&mut self) {
        self.history = History::default();
    }

    /// Remove all configured overlays from `frame` in place.
    ///
    /// When `temporal_radius > 0`, uses lightweight causal exponential smoothing across
    /// consecutive frames so it needs zero lookahead and works directly inside streaming
    /// `FnMut(&mut Frame)` pipelines. For centered `t-r..=t+r` smoothing, use [`SmoothQueue`].
    pub fn apply(&mut self, frame: &mut Frame) {
        let before = std::mem::take(&mut self.history);
        if let Some(after) = self.apply_after(frame, || Some(before)) {
            self.history = after;
        }
    }

    /// [`Self::apply`] with the history handed in. `before` may wait for another thread to finish
    /// the frame before, so the first region's fill (nearly all of the work) is made ahead of it.
    /// `None`, with the frame as it was, when `before` has nothing to give.
    pub(crate) fn apply_after(
        &self,
        frame: &mut Frame,
        before: impl FnOnce() -> Option<History>,
    ) -> Option<History> {
        let t = frame.pts.seconds();
        let regions = self.active_regions(frame.w, frame.h, t);
        let fill = |frame: &Frame, (rect, mask): &(Rect, Vec<bool>)| {
            compute_crop_fill_temporal(
                &[frame],
                &[1.0],
                frame,
                *rect,
                mask,
                self.opts,
                self.with_texture,
            )
        };
        let mut first = regions.first().map(|region| fill(frame, region));
        let mut history = before()?;
        // Reset causal state on backward seek or large timestamp gap (> 0.25 s).
        if history
            .last_pts
            .is_some_and(|prev| t < prev || t - prev > 0.25)
        {
            history.causal.clear();
        }
        history.last_pts = Some(t);

        let blend_prev = if self.opts.temporal_radius == 0 {
            0.0f32
        } else {
            // Smooth causal decay roughly matching a (2r + 1)-frame centered window.
            (self.opts.temporal_radius as f32 / (self.opts.temporal_radius as f32 + 1.5)).min(0.65)
        };

        let mut next_causal = Vec::with_capacity(regions.len());
        for region in &regions {
            let mut crop = first.take().unwrap_or_else(|| fill(frame, region));
            if blend_prev > 0.0 {
                if let Some((_, prev_fill)) = history
                    .causal
                    .iter()
                    .find(|(r, p)| *r == crop.padded && p.len() == crop.fill.len())
                {
                    let cur_w = 1.0 - blend_prev;
                    for (c, &p) in crop.fill.iter_mut().zip(prev_fill.iter()) {
                        *c = *c * cur_w + p * blend_prev;
                    }
                }
            }
            write_crop_fill(frame, &crop);
            if blend_prev > 0.0 {
                next_causal.push((crop.padded, crop.fill));
            }
        }
        history.causal = next_causal;
        Some(history)
    }

    /// Active `(rect, local core mask)` regions at timestamp `t`.
    pub(crate) fn active_regions(&self, w: usize, h: usize, t: f64) -> Vec<(Rect, Vec<bool>)> {
        let mut out = Vec::new();
        for (rect, mask) in &self.statics {
            out.push((*rect, mask.clone()));
        }
        // Merge timed boxes active at `t` that touch so multi-line subtitles fill as one clean pill.
        let mut boxes: Vec<Rect> = Vec::new();
        for &(start, end, bbox) in self
            .spans
            .iter()
            .filter(|s| s.0 - SPAN_MARGIN <= t && t <= s.1 + SPAN_MARGIN)
        {
            let _ = (start, end);
            let mut b = clamp_even(bbox, w, h);
            if b.2 <= b.0 || b.3 <= b.1 {
                continue;
            }
            while let Some(k) = boxes.iter().position(|&o| touches(o, b)) {
                b = union(b, boxes.swap_remove(k));
            }
            boxes.push(b);
        }
        for b in boxes {
            let area = (b.2 - b.0) * (b.3 - b.1);
            out.push((b, vec![true; area]));
        }
        out
    }
}

/// Centered temporal smoothing queue wrapping [`SmoothRemover`].
///
/// Buffers `temporal_radius` frames ahead so each output frame blends fills from
/// `t - r ..= t + r` with symmetric bell weights (zero lag, maximum stability).
pub struct SmoothQueue {
    remover: SmoothRemover,
    radius: usize,
    buf: VecDeque<BufferedFrame>,
}

struct BufferedFrame {
    frame: Frame,
    crops: Vec<CropFill>,
}

impl SmoothQueue {
    /// Wrap `remover` in a centered temporal-smoothing queue.
    pub fn new(remover: SmoothRemover) -> Self {
        let radius = remover.opts.temporal_radius;
        Self {
            remover,
            radius,
            buf: VecDeque::with_capacity(radius * 2 + 2),
        }
    }

    /// Push the next decoded frame in timestamp order; returns a cleaned frame once the
    /// centered window is full (immediately when `temporal_radius == 0`).
    pub fn push(&mut self, mut frame: Frame) -> Option<Frame> {
        if self.radius == 0 {
            self.remover.apply(&mut frame);
            return Some(frame);
        }
        let t = frame.pts.seconds();
        let regions = self.remover.active_regions(frame.w, frame.h, t);
        let crops = regions
            .into_iter()
            .map(|(rect, mask)| compute_crop_fill(&frame, rect, &mask, self.remover.opts))
            .collect();
        self.buf.push_back(BufferedFrame { frame, crops });

        if self.buf.len() <= self.radius {
            return None;
        }
        let center = self.buf.len() - 1 - self.radius;
        let out = self.emit_at(center);
        if self.buf.len() > self.radius * 2 {
            self.buf.pop_front();
        }
        Some(out)
    }

    /// Flush all remaining buffered frames at the end of a video or chunk.
    pub fn flush(&mut self) -> Vec<Frame> {
        if self.radius == 0 || self.buf.is_empty() {
            return Vec::new();
        }
        // Frames already emitted live at indices `0..self.buf.len().saturating_sub(self.radius)`
        // when we've been running steady-state. Emit the trailing un-emitted tail.
        let already_emitted = self.buf.len().saturating_sub(self.radius);
        let mut out = Vec::with_capacity(self.buf.len() - already_emitted);
        for idx in already_emitted..self.buf.len() {
            out.push(self.emit_at(idx));
        }
        self.buf.clear();
        out
    }

    fn emit_at(&self, center: usize) -> Frame {
        let mut frame = self.buf[center].frame.clone();
        let weights = bell_weights(self.radius);

        for crop in &self.buf[center].crops {
            let mut blended = vec![0.0f32; crop.fill.len()];
            let mut wsum = 0.0f32;

            for (wi, &w) in weights.iter().enumerate() {
                let offset = wi as isize - self.radius as isize;
                let j = (center as isize + offset).clamp(0, (self.buf.len() - 1) as isize) as usize;
                // Reuse matching crop from neighbor `j` if the same box is active there; otherwise
                // fall back to `center`'s own fill so we never mix mismatched regions.
                let src = self.buf[j]
                    .crops
                    .iter()
                    .find(|c| c.padded == crop.padded && c.fill.len() == crop.fill.len())
                    .map_or(crop.fill.as_slice(), |c| c.fill.as_slice());
                for (b, &v) in blended.iter_mut().zip(src.iter()) {
                    *b += v * w;
                }
                wsum += w;
            }
            if wsum > 0.0 {
                let inv = 1.0 / wsum;
                for b in &mut blended {
                    *b *= inv;
                }
            }
            let stabilized = CropFill {
                padded: crop.padded,
                fill: blended,
                alpha: crop.alpha.clone(),
            };
            write_crop_fill(&mut frame, &stabilized);
        }
        frame
    }
}

/// Apply feathered smooth fill directly to a single `(rect, core_mask)` on `frame` in place.
///
/// Useful when a caller already has a custom mask (e.g. from an external detector or UI box).
pub fn smooth_fill_region(frame: &mut Frame, rect: Rect, core_mask: &[bool], opts: SmoothOptions) {
    let crop = compute_crop_fill(frame, rect, core_mask, opts);
    write_crop_fill(frame, &crop);
}

/// Apply temporally stabilized feathered smooth fill to `(rect, core_mask)` on `out`, blending
/// border pixels from `neighbors` using `weights` before running the linear pull-push fill once.
pub fn smooth_fill_temporal(
    neighbors: &[&Frame],
    weights: &[f32],
    out: &mut Frame,
    rect: Rect,
    core_mask: &[bool],
    opts: SmoothOptions,
) {
    if neighbors.is_empty() || neighbors.len() != weights.len() {
        smooth_fill_region(out, rect, core_mask, opts);
        return;
    }
    let crop = compute_crop_fill_temporal(neighbors, weights, out, rect, core_mask, opts, false);
    write_crop_fill(out, &crop);
}

/// Apply frequency-separated texture-preserving fill ([`crate::Method::Texture`]) to
/// `(rect, core_mask)` on `out`: temporally stabilized pull-push base color from `neighbors` +
/// real soft-clamped high-frequency surface texture mirrored from clean pixels directly above
/// and below the mask on `out`.
pub fn texture_fill_temporal(
    neighbors: &[&Frame],
    weights: &[f32],
    out: &mut Frame,
    rect: Rect,
    core_mask: &[bool],
    opts: SmoothOptions,
) {
    let crop = if neighbors.is_empty() || neighbors.len() != weights.len() {
        compute_crop_fill_temporal(&[out], &[1.0], out, rect, core_mask, opts, true)
    } else {
        compute_crop_fill_temporal(neighbors, weights, out, rect, core_mask, opts, true)
    };
    write_crop_fill(out, &crop);
}

/// Apply [`crate::Method::Texture`] to a single frame `(rect, core_mask)` in place.
pub fn texture_fill_region(frame: &mut Frame, rect: Rect, core_mask: &[bool], opts: SmoothOptions) {
    let crop = compute_crop_fill_temporal(&[frame], &[1.0], frame, rect, core_mask, opts, true);
    write_crop_fill(frame, &crop);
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

/// Precomputed filled crop (planar Y, Cb, Cr in `0..1`) + smooth alpha mask (`0..1`) for `padded`.
pub(crate) struct CropFill {
    pub(crate) padded: Rect,
    /// Planar `(3, ph, pw)` in `0.0..=1.0` (`[Y, Cb, Cr]`).
    pub(crate) fill: Vec<f32>,
    /// Per-pixel feather alpha `(ph * pw)` in `0.0..=1.0`.
    pub(crate) alpha: Vec<f32>,
}

/// Compute the feathered pull-push smooth fill for `(rect, core_mask)` on `frame`.
pub(crate) fn compute_crop_fill(
    frame: &Frame,
    rect: Rect,
    core_mask: &[bool],
    opts: SmoothOptions,
) -> CropFill {
    compute_crop_fill_temporal(&[frame], &[1.0], frame, rect, core_mask, opts, false)
}

fn compute_crop_fill_temporal(
    neighbors: &[&Frame],
    weights: &[f32],
    current: &Frame,
    rect: Rect,
    core_mask: &[bool],
    opts: SmoothOptions,
    with_texture: bool,
) -> CropFill {
    let (fw, fh) = (current.w, current.h);
    let (rx0, ry0, rx1, ry1) = clamp_even(rect, fw, fh);
    let (rw, rh) = (rx1.saturating_sub(rx0), ry1.saturating_sub(ry0));
    if rw == 0 || rh == 0 || core_mask.len() != rw * rh || !core_mask.iter().any(|&b| b) {
        return CropFill {
            padded: (rx0, ry0, rx0, ry0),
            fill: Vec::new(),
            alpha: Vec::new(),
        };
    }

    let expand = SmoothOptions::scale_px(opts.expand, fh);
    let feather = SmoothOptions::scale_px(opts.feather, fh);
    let border_blur = SmoothOptions::scale_px(opts.border_blur, fh);
    let hf_radius = if with_texture {
        SmoothOptions::scale_px(opts.texture_radius, fh)
    } else {
        0
    };
    let pad_x = (expand + feather + border_blur + hf_radius + 16).max(20);
    let pad_y = if with_texture {
        pad_x.max(rh + expand + 20)
    } else {
        pad_x
    };

    let px0 = rx0.saturating_sub(pad_x) & !1;
    let py0 = ry0.saturating_sub(pad_y) & !1;
    let px1 = ((rx1 + pad_x + 1) & !1).min(fw & !1);
    let py1 = ((ry1 + pad_y + 1) & !1).min(fh & !1);
    let (pw, ph) = (px1 - px0, py1 - py0);
    let plane = pw * ph;

    // Place core_mask inside the padded crop.
    let mut core = vec![false; plane];
    let ox = rx0 - px0;
    let oy = ry0 - py0;
    for y in 0..rh {
        let src = &core_mask[y * rw..(y + 1) * rw];
        let dst = &mut core[(oy + y) * pw + ox..(oy + y) * pw + ox + rw];
        dst.copy_from_slice(src);
    }

    // The distance transform and low-frequency pull-push base fill carry zero high-frequency
    // detail: running them at half resolution is 3–4× faster and visually identical (at 480p
    // too: 6.3 → 2.2 ms for a subtitle band, Dec 3), while full-resolution vertical texture
    // transfer (if enabled) still runs natively.
    let half_res = pw >= 32 && ph >= 32;
    let (inner, alpha, mut fill) = if half_res {
        let (sw, sh) = (pw / 2, ph / 2);
        let s_plane = sw * sh;
        let mut s_core = vec![false; s_plane];
        for sy in 0..sh {
            let y0 = sy * 2;
            let y1 = (y0 + 1).min(ph - 1);
            for sx in 0..sw {
                let x0 = sx * 2;
                let x1 = (x0 + 1).min(pw - 1);
                s_core[sy * sw + sx] = core[y0 * pw + x0]
                    || core[y0 * pw + x1]
                    || core[y1 * pw + x0]
                    || core[y1 * pw + x1];
            }
        }
        let s_expand = expand.div_ceil(2);
        let s_feather = feather.div_ceil(2);
        let s_border = border_blur.div_ceil(2);

        let s_inner: Vec<bool> = if s_expand > 0 {
            let d2 = edt_sq(&s_core, sw, sh);
            let r2 = (s_expand as f32) * (s_expand as f32);
            d2.into_iter().map(|v| v <= r2).collect()
        } else {
            s_core
        };
        let s_alpha: Vec<f32> = if s_feather > 0 {
            let d2 = edt_sq(&s_inner, sw, sh);
            let f_inv = 1.0 / (s_feather as f32);
            d2.into_iter()
                .zip(s_inner.iter())
                .map(|(sq, &inside)| {
                    if inside {
                        1.0
                    } else {
                        let t = (sq.sqrt() * f_inv).min(1.0);
                        let c = 0.5 * (1.0 + (std::f32::consts::PI * t).cos());
                        c * c.sqrt()
                    }
                })
                .collect()
        } else {
            s_inner.iter().map(|&b| if b { 1.0 } else { 0.0 }).collect()
        };

        // Extract temporally weighted crop directly at half resolution (2×2 box average).
        let mut s_fill = vec![0.0f32; 3 * s_plane];
        let mut wsum = 0.0f32;
        for (&f, &w) in neighbors.iter().zip(weights.iter()) {
            if f.w == fw && f.h == fh && w > 0.0 {
                accumulate_nv12_crop_half(f, (px0, py0, px1, py1), sw, sh, w, &mut s_fill);
                wsum += w;
            }
        }
        if wsum > 0.0 && (wsum - 1.0).abs() > 1e-5 {
            let inv = 1.0 / wsum;
            for v in &mut s_fill {
                *v *= inv;
            }
        }

        pushpull_fill_3ch(&mut s_fill, &s_inner, sh, sw);
        let s_pre_blur = if with_texture {
            (s_border / 2).max(1)
        } else {
            s_border
        };
        if s_pre_blur > 0 {
            s_fill = box_blur_3ch(&s_fill, sw, sh, s_pre_blur);
            pushpull_fill_3ch(&mut s_fill, &s_inner, sh, sw);
        }
        if !with_texture && s_feather >= 4 {
            s_fill = box_blur_3ch(&s_fill, sw, sh, (s_feather / 4).max(1));
        }

        let alpha = upsample_1ch_bilinear(&s_alpha, sw, sh, pw, ph);
        let fill = upsample_3ch_bilinear(&s_fill, sw, sh, pw, ph);
        let inner: Vec<bool> = alpha.iter().map(|&a| a >= 0.999).collect();
        (inner, alpha, fill)
    } else {
        // 1. Rounded elliptical expansion via exact squared Euclidean distance from `core`.
        let inner: Vec<bool> = if expand > 0 {
            let d2 = edt_sq(&core, pw, ph);
            let r2 = (expand as f32) * (expand as f32);
            d2.into_iter().map(|v| v <= r2).collect()
        } else {
            core
        };

        // 2. Smooth feathered falloff outside `inner` (gentle ease-out curve melts the box border).
        let alpha: Vec<f32> = if feather > 0 {
            let d2 = edt_sq(&inner, pw, ph);
            let f_inv = 1.0 / (feather as f32);
            d2.into_iter()
                .zip(inner.iter())
                .map(|(sq, &inside)| {
                    if inside {
                        1.0
                    } else {
                        let t = (sq.sqrt() * f_inv).min(1.0);
                        let c = 0.5 * (1.0 + (std::f32::consts::PI * t).cos());
                        c * c.sqrt() // c^1.5: softer tail into the real background
                    }
                })
                .collect()
        } else {
            inner.iter().map(|&b| if b { 1.0 } else { 0.0 }).collect()
        };

        // 3. Extract weighted temporal blend of planar YUV (0..1) directly from NV12 crops.
        let yuv = if neighbors.len() == 1 {
            extract_nv12_crop(neighbors[0], (px0, py0, px1, py1))
        } else {
            let mut acc = vec![0.0f32; 3 * plane];
            let mut wsum = 0.0f32;
            for (&f, &w) in neighbors.iter().zip(weights.iter()) {
                if f.w == fw && f.h == fh && w > 0.0 {
                    accumulate_nv12_crop(f, (px0, py0, px1, py1), w, &mut acc);
                    wsum += w;
                }
            }
            if wsum > 0.0 && (wsum - 1.0).abs() > 1e-5 {
                let inv = 1.0 / wsum;
                for v in &mut acc {
                    *v *= inv;
                }
            }
            acc
        };

        // 4. First erase masked pixels cleanly via pull-push (so bright text can NEVER bleed into
        //    the clean border during pre-blurring!), then smooth the border and re-fill cleanly.
        let mut fill = yuv;
        pushpull_fill_3ch(&mut fill, &inner, ph, pw);
        let pre_blur = if with_texture {
            (border_blur / 2).max(1)
        } else {
            border_blur
        };
        if pre_blur > 0 {
            fill = box_blur_3ch(&fill, pw, ph, pre_blur);
            pushpull_fill_3ch(&mut fill, &inner, ph, pw);
        }
        if !with_texture && feather >= 4 {
            fill = box_blur_3ch(&fill, pw, ph, (feather / 4).max(1));
        }
        (inner, alpha, fill)
    };

    // 6. Transfer real high-frequency surface texture (Option 5) at native resolution when enabled.
    if with_texture && opts.texture_strength > 0 && hf_radius > 0 {
        let cur_y: Vec<f32> = (py0..py1)
            .flat_map(|y| current.y[y * current.w + px0..y * current.w + px1].iter())
            .map(|&v| v as f32 / 255.0)
            .collect();
        apply_vertical_texture_transfer(
            &cur_y,
            &mut fill,
            &inner,
            pw,
            ph,
            fh,
            hf_radius,
            opts.texture_strength,
        );
    }

    CropFill {
        padded: (px0, py0, px1, py1),
        fill,
        alpha,
    }
}

/// Extract soft-clamped high-frequency luma detail from clean pixels outside `inner` on the
/// current frame, mirror it smoothly from immediately above & below each masked column run, and
/// add it onto the low-frequency `low_freq` fill. Luma only: chroma is half resolution in the
/// source and its detail was clamped to half of luma's, too little to see, for two thirds of the
/// cost (Dec 3).
#[allow(clippy::too_many_arguments)]
fn apply_vertical_texture_transfer(
    cur_y: &[f32],
    low_freq: &mut [f32],
    inner: &[bool],
    pw: usize,
    ph: usize,
    frame_h: usize,
    hf_radius: usize,
    strength_pct: u8,
) {
    let plane = pw * ph;
    let clean_base: Vec<f32> = (0..plane)
        .map(|i| if inner[i] { low_freq[i] } else { cur_y[i] })
        .collect();
    let blurred = box_blur_3ch(&clean_base, pw, ph, hf_radius);

    const CLAMP: f32 = 0.16;
    let hf: Vec<f32> = (0..plane)
        .map(|i| {
            if inner[i] {
                0.0
            } else {
                CLAMP * ((clean_base[i] - blurred[i]) / CLAMP).tanh()
            }
        })
        .collect();

    let max_mirror = SmoothOptions::scale_px(26, frame_h).max(8);
    let min_strip = SmoothOptions::scale_px(12, frame_h).max(8);
    let mut tex = vec![0.0f32; plane];
    for x in 0..pw {
        let mut y = 0;
        while y < ph {
            if !inner[y * pw + x] {
                y += 1;
                continue;
            }
            let s = y;
            while y < ph && inner[y * pw + x] {
                y += 1;
            }
            let e = y;
            let run_h = e - s;
            let has_top = s >= min_strip;
            let has_bot = e + min_strip <= ph;
            let top_span = s.min(max_mirror).max(1);
            let bot_span = (ph - e).min(max_mirror).max(1);

            for k in 0..run_h {
                let row = (s + k) * pw + x;
                let top = || hf[(s - 1 - (k % top_span)) * pw + x];
                let bot = || hf[(e + ((run_h - 1 - k) % bot_span)).min(ph - 1) * pw + x];
                tex[row] = if has_top && has_bot {
                    let wt_top = (run_h - k) as f32 / (run_h + 1) as f32;
                    wt_top * top() + (1.0 - wt_top) * bot()
                } else if has_top {
                    top()
                } else if has_bot {
                    bot()
                } else {
                    0.0
                };
            }
        }
    }

    let mut tex_smooth = vec![0.0f32; plane];
    box_blur_pass(&tex, &mut tex_smooth, pw, ph, 1);

    let strength = (strength_pct.min(100) as f32) / 100.0;
    for i in 0..plane {
        let gain = if inner[i] { 0.95 } else { 0.25 } * strength;
        low_freq[i] = (low_freq[i] + tex_smooth[i] * gain).clamp(0.0, 1.0);
    }
}

/// Blend `crop` back into NV12 `frame` (only touching pixels where `alpha > 0`).
pub(crate) fn write_crop_fill(frame: &mut Frame, crop: &CropFill) {
    let (px0, py0, px1, py1) = crop.padded;
    let (pw, ph) = (px1.saturating_sub(px0), py1.saturating_sub(py0));
    if pw == 0 || ph == 0 || crop.alpha.is_empty() {
        return;
    }
    let plane = pw * ph;
    let fw = frame.w;

    // Luma (Y)
    for y in 0..ph {
        let row = (py0 + y) * fw + px0;
        let crow = y * pw;
        for x in 0..pw {
            let a = crop.alpha[crow + x];
            if a <= 1e-4 {
                continue;
            }
            let gi = row + x;
            let orig = frame.y[gi] as f32 / 255.0;
            let v = orig * (1.0 - a) + crop.fill[crow + x] * a;
            frame.y[gi] = (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        }
    }

    // Chroma (NV12 interleaved Cb, Cr at half resolution: average 2x2 alpha & fill)
    for cy in 0..(ph / 2) {
        let y0 = cy * 2;
        let y1 = y0 + 1;
        let uv_row = (py0 / 2 + cy) * fw + px0;
        for cx in 0..(pw / 2) {
            let x0 = cx * 2;
            let x1 = x0 + 1;
            let i00 = y0 * pw + x0;
            let i01 = y0 * pw + x1;
            let i10 = y1 * pw + x0;
            let i11 = y1 * pw + x1;
            let a = 0.25 * (crop.alpha[i00] + crop.alpha[i01] + crop.alpha[i10] + crop.alpha[i11]);
            if a <= 1e-4 {
                continue;
            }
            let u_fill = 0.25
                * (crop.fill[plane + i00]
                    + crop.fill[plane + i01]
                    + crop.fill[plane + i10]
                    + crop.fill[plane + i11]);
            let v_fill = 0.25
                * (crop.fill[2 * plane + i00]
                    + crop.fill[2 * plane + i01]
                    + crop.fill[2 * plane + i10]
                    + crop.fill[2 * plane + i11]);
            let ci = uv_row + cx * 2;
            let orig_u = frame.uv[ci] as f32 / 255.0;
            let orig_v = frame.uv[ci + 1] as f32 / 255.0;
            frame.uv[ci] = ((orig_u * (1.0 - a) + u_fill * a).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            frame.uv[ci + 1] =
                ((orig_v * (1.0 - a) + v_fill * a).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        }
    }
}

/// Extract planar `(3, ph, pw)` `[Y, Cb, Cr]` in `0.0..=1.0` from NV12 `frame`.
fn extract_nv12_crop(frame: &Frame, rect: Rect) -> Vec<f32> {
    let (pw, ph) = (rect.2 - rect.0, rect.3 - rect.1);
    let mut out = vec![0.0f32; 3 * pw * ph];
    accumulate_nv12_crop(frame, rect, 1.0, &mut out);
    out
}

fn accumulate_nv12_crop(frame: &Frame, (px0, py0, px1, py1): Rect, weight: f32, out: &mut [f32]) {
    let (pw, ph) = (px1 - px0, py1 - py0);
    let plane = pw * ph;
    let fw = frame.w;
    let scale = weight / 255.0;
    for y in 0..ph {
        let fy = py0 + y;
        let yrow = fy * fw + px0;
        let uvrow = (fy / 2) * fw + px0;
        let crow = y * pw;
        for x in 0..pw {
            out[crow + x] += frame.y[yrow + x] as f32 * scale;
            let ci = uvrow + (x & !1);
            out[plane + crow + x] += frame.uv[ci] as f32 * scale;
            out[2 * plane + crow + x] += frame.uv[ci + 1] as f32 * scale;
        }
    }
}

/// Extract a weighted 2×2 box-averaged half-resolution planar YUV crop directly from NV12.
fn accumulate_nv12_crop_half(
    frame: &Frame,
    (px0, py0, px1, py1): Rect,
    sw: usize,
    sh: usize,
    weight: f32,
    out: &mut [f32],
) {
    let _ = (px1, py1);
    let s_plane = sw * sh;
    let fw = frame.w;
    let y_scale = weight / (4.0 * 255.0);
    let uv_scale = weight / 255.0;
    for sy in 0..sh {
        let fy0 = py0 + sy * 2;
        let fy1 = (fy0 + 1).min(frame.h - 1);
        let yrow0 = fy0 * fw + px0;
        let yrow1 = fy1 * fw + px0;
        let uvrow = (fy0 / 2) * fw + px0;
        let srow = sy * sw;
        for sx in 0..sw {
            let x0 = sx * 2;
            let x1 = x0 + 1;
            let y_sum = frame.y[yrow0 + x0] as f32
                + frame.y[yrow0 + x1] as f32
                + frame.y[yrow1 + x0] as f32
                + frame.y[yrow1 + x1] as f32;
            let pi = srow + sx;
            out[pi] += y_sum * y_scale;
            let ci = uvrow + x0;
            out[s_plane + pi] += frame.uv[ci] as f32 * uv_scale;
            out[2 * s_plane + pi] += frame.uv[ci + 1] as f32 * uv_scale;
        }
    }
}

fn upsample_1ch_bilinear(src: &[f32], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<f32> {
    let mut out = vec![0.0f32; dw * dh];
    let sx_scale = sw as f32 / dw as f32;
    let sy_scale = sh as f32 / dh as f32;
    for dy in 0..dh {
        let fy = ((dy as f32 + 0.5) * sy_scale - 0.5).clamp(0.0, (sh - 1) as f32);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let ty = fy - y0 as f32;
        let drow = dy * dw;
        let r0 = y0 * sw;
        let r1 = y1 * sw;
        for dx in 0..dw {
            let fx = ((dx as f32 + 0.5) * sx_scale - 0.5).clamp(0.0, (sw - 1) as f32);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let tx = fx - x0 as f32;
            let v0 = src[r0 + x0] * (1.0 - tx) + src[r0 + x1] * tx;
            let v1 = src[r1 + x0] * (1.0 - tx) + src[r1 + x1] * tx;
            out[drow + dx] = v0 * (1.0 - ty) + v1 * ty;
        }
    }
    out
}

fn upsample_3ch_bilinear(src: &[f32], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<f32> {
    let s_plane = sw * sh;
    let d_plane = dw * dh;
    let mut out = vec![0.0f32; 3 * d_plane];
    let sx_scale = sw as f32 / dw as f32;
    let sy_scale = sh as f32 / dh as f32;
    for dy in 0..dh {
        let fy = ((dy as f32 + 0.5) * sy_scale - 0.5).clamp(0.0, (sh - 1) as f32);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let ty = fy - y0 as f32;
        let drow = dy * dw;
        let r0 = y0 * sw;
        let r1 = y1 * sw;
        for dx in 0..dw {
            let fx = ((dx as f32 + 0.5) * sx_scale - 0.5).clamp(0.0, (sw - 1) as f32);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let tx = fx - x0 as f32;
            let di = drow + dx;
            for c in 0..3 {
                let base = c * s_plane;
                let v0 = src[base + r0 + x0] * (1.0 - tx) + src[base + r0 + x1] * tx;
                let v1 = src[base + r1 + x0] * (1.0 - tx) + src[base + r1 + x1] * tx;
                out[c * d_plane + di] = v0 * (1.0 - ty) + v1 * ty;
            }
        }
    }
    out
}

/// Exact 2D squared Euclidean distance transform (Felzenszwalb & Huttenlocher, O(W·H)).
/// Returns squared distance from every pixel to the nearest `true` pixel in `seed`.
fn edt_sq(seed: &[bool], w: usize, h: usize) -> Vec<f32> {
    const INF: f32 = 1e20;
    if w == 0 {
        return Vec::new();
    }
    let mut d = vec![INF; w * h];
    // Column costs are binary, so the closest seed above or below gives the squared cost.
    // Walk both directions by rows to avoid a strided read through the mask for each column.
    let mut nearest = vec![None; w];
    for (y, (seeds, distances)) in seed.chunks_exact(w).zip(d.chunks_exact_mut(w)).enumerate() {
        for ((last, &seed), distance) in nearest.iter_mut().zip(seeds).zip(distances) {
            if seed {
                *last = Some(y);
            }
            if let Some(above) = *last {
                let dy = (y - above) as f32;
                *distance = dy * dy;
            }
        }
    }
    nearest.fill(None);
    for (y, (seeds, distances)) in seed
        .chunks_exact(w)
        .zip(d.chunks_exact_mut(w))
        .enumerate()
        .rev()
    {
        for ((last, &seed), distance) in nearest.iter_mut().zip(seeds).zip(distances) {
            if seed {
                *last = Some(y);
            }
            if let Some(below) = *last {
                let dy = (below - y) as f32;
                *distance = distance.min(dy * dy);
            }
        }
    }

    // The row pass combines the vertical costs with horizontal distances.
    let mut f = vec![0.0f32; w];
    let mut v = vec![0usize; w];
    let mut z = vec![0.0f32; w + 1];
    for row in d.chunks_exact_mut(w) {
        f.copy_from_slice(row);
        edt_1d(&f, &mut v, &mut z, |x, val| row[x] = val);
    }
    d
}

fn edt_1d(f: &[f32], v: &mut [usize], z: &mut [f32], mut write: impl FnMut(usize, f32)) {
    let n = f.len();
    if n == 0 {
        return;
    }
    let mut k = 0usize;
    v[0] = 0;
    z[0] = f32::NEG_INFINITY;
    z[1] = f32::INFINITY;
    for q in 1..n {
        let fq = f[q];
        let mut s;
        loop {
            let vk = v[k];
            let num = (fq + (q * q) as f32) - (f[vk] + (vk * vk) as f32);
            let den = 2.0 * (q as f32 - vk as f32);
            s = num / den;
            if s <= z[k] {
                if k == 0 {
                    break;
                }
                k -= 1;
            } else {
                break;
            }
        }
        k += 1;
        v[k] = q;
        z[k] = s;
        z[k + 1] = f32::INFINITY;
    }
    let mut k = 0usize;
    for q in 0..n {
        let qf = q as f32;
        while z[k + 1] < qf {
            k += 1;
        }
        let dx = qf - v[k] as f32;
        write(q, dx * dx + f[v[k]]);
    }
}

/// Fast separable two-pass box blur (approximates Gaussian) on planar `(3, h, w)`.
fn box_blur_3ch(src: &[f32], w: usize, h: usize, radius: usize) -> Vec<f32> {
    if radius == 0 || w == 0 || h == 0 {
        return src.to_vec();
    }
    let mut cur = src.to_vec();
    let mut tmp = vec![0.0f32; cur.len()];
    for _ in 0..2 {
        box_blur_pass(&cur, &mut tmp, w, h, radius);
        std::mem::swap(&mut cur, &mut tmp);
    }
    cur
}

/// One box blur of radius `r` over each `w × h` plane of `src` (as many as it holds), into `dst`.
/// Both passes walk rows (the vertical one keeps a running sum per column), so they stay in cache.
fn box_blur_pass(src: &[f32], dst: &mut [f32], w: usize, h: usize, r: usize) {
    let plane = w * h;
    if plane == 0 {
        return;
    }
    let mut mid = vec![0.0f32; plane];
    let mut sum = vec![0.0f32; w];
    let inv = 1.0 / (2 * r + 1) as f32;

    for (s, d) in src.chunks_exact(plane).zip(dst.chunks_exact_mut(plane)) {
        // Horizontal running sum (edge-clamped)
        for y in 0..h {
            let row = y * w;
            let mut acc = s[row] * (r as f32 + 1.0);
            for k in 1..=r {
                acc += s[row + k.min(w - 1)];
            }
            mid[row] = acc * inv;
            for x in 1..w {
                acc += s[row + (x + r).min(w - 1)] - s[row + x.saturating_sub(r + 1)];
                mid[row + x] = acc * inv;
            }
        }
        // Vertical running sum (edge-clamped), a row at a time
        for x in 0..w {
            sum[x] = mid[x] * (r as f32 + 1.0);
        }
        for k in 1..=r {
            let row = k.min(h - 1) * w;
            for x in 0..w {
                sum[x] += mid[row + x];
            }
        }
        d[..w].iter_mut().zip(&sum).for_each(|(o, &v)| *o = v * inv);
        for y in 1..h {
            let add = (y + r).min(h - 1) * w;
            let sub = y.saturating_sub(r + 1) * w;
            let out = y * w;
            for x in 0..w {
                sum[x] += mid[add + x] - mid[sub + x];
                d[out + x] = sum[x] * inv;
            }
        }
    }
}

/// Normalized pull-push area pyramid fill on planar `(3, h, w)` for pixels where `hole[i]` is true.
fn pushpull_fill_3ch(img: &mut [f32], hole: &[bool], h: usize, w: usize) {
    let plane = h * w;
    if !hole.iter().any(|&b| b) {
        return;
    }
    let valid: Vec<f32> = hole.iter().map(|&b| if b { 0.0 } else { 1.0 }).collect();
    let mut levels: Vec<(Vec<f32>, Vec<f32>, usize, usize)> = Vec::new();
    let mut iv = vec![0.0f32; 3 * plane];
    for ch in 0..3 {
        for i in 0..plane {
            iv[ch * plane + i] = img[ch * plane + i] * valid[i];
        }
    }
    levels.push((iv, valid.clone(), h, w));
    while let Some((iv, vv, lh, lw)) = levels.last() {
        if (*lh).max(*lw) <= 1 || vv.iter().copied().fold(f32::INFINITY, f32::min) > 1e-6 {
            break;
        }
        let (nh, nw) = ((*lh).div_ceil(2).max(1), (*lw).div_ceil(2).max(1));
        let niv = downsample_2x(iv, 3, *lh, *lw, nh, nw);
        let nvv = downsample_2x(vv, 1, *lh, *lw, nh, nw);
        levels.push((niv, nvv, nh, nw));
    }

    let nvis: f32 = valid.iter().sum();
    let mut mean = [0.5f32; 3];
    if nvis > 0.0 {
        for ch in 0..3 {
            mean[ch] = (0..plane)
                .map(|i| img[ch * plane + i] * valid[i])
                .sum::<f32>()
                / nvis;
        }
    }
    let Some((iv, vv, mut ch_h, mut ch_w)) = levels.last().cloned() else {
        return;
    };
    let lp = ch_h * ch_w;
    let mut cur = vec![0.0f32; 3 * lp];
    for c in 0..3 {
        for i in 0..lp {
            cur[c * lp + i] = if vv[i] > 1e-6 {
                iv[c * lp + i] / vv[i].max(1e-6)
            } else {
                mean[c]
            };
        }
    }
    for (iv, vv, lh, lw) in levels[..levels.len() - 1].iter().rev() {
        let up = bilinear_resize(&cur, 3, ch_h, ch_w, *lh, *lw);
        let lp = lh * lw;
        cur = vec![0.0f32; 3 * lp];
        for c in 0..3 {
            for i in 0..lp {
                cur[c * lp + i] = iv[c * lp + i] + up[c * lp + i] * (1.0 - vv[i].clamp(0.0, 1.0));
            }
        }
        ch_h = *lh;
        ch_w = *lw;
    }
    for c in 0..3 {
        for i in 0..plane {
            if hole[i] {
                img[c * plane + i] = cur[c * plane + i];
            }
        }
    }
}

/// Fast zero-overhead 2x box downsample (`nh = ceil(h / 2)`, `nw = ceil(w / 2)`).
fn downsample_2x(x: &[f32], c: usize, h: usize, w: usize, nh: usize, nw: usize) -> Vec<f32> {
    let in_plane = h * w;
    let out_plane = nh * nw;
    let mut out = vec![0.0f32; c * out_plane];
    for ch in 0..c {
        let src = &x[ch * in_plane..(ch + 1) * in_plane];
        let dst = &mut out[ch * out_plane..(ch + 1) * out_plane];
        for oy in 0..nh {
            let y0 = oy * 2;
            let y1 = (y0 + 1).min(h - 1);
            let r0 = y0 * w;
            let r1 = y1 * w;
            let drow = oy * nw;
            for ox in 0..nw {
                let x0 = ox * 2;
                let x1 = (x0 + 1).min(w - 1);
                dst[drow + ox] = 0.25 * (src[r0 + x0] + src[r0 + x1] + src[r1 + x0] + src[r1 + x1]);
            }
        }
    }
    out
}

fn bilinear_resize(x: &[f32], c: usize, h: usize, w: usize, nh: usize, nw: usize) -> Vec<f32> {
    let taps = |n: usize, m: usize| -> Vec<(usize, usize, f32)> {
        let scale = n as f32 / m as f32;
        (0..m)
            .map(|i| {
                let s = ((i as f32 + 0.5) * scale - 0.5).max(0.0);
                let i0 = (s.floor() as usize).min(n - 1);
                let i1 = (i0 + 1).min(n - 1);
                (i0, i1, s - i0 as f32)
            })
            .collect()
    };
    let ty = taps(h, nh);
    let tx = taps(w, nw);
    let mut out = vec![0.0f32; c * nh * nw];
    for ch in 0..c {
        let p = &x[ch * h * w..][..h * w];
        for (oy, &(y0, y1, fy)) in ty.iter().enumerate() {
            for (ox, &(x0, x1, fx)) in tx.iter().enumerate() {
                let a = p[y0 * w + x0] * (1.0 - fx) + p[y0 * w + x1] * fx;
                let b = p[y1 * w + x0] * (1.0 - fx) + p[y1 * w + x1] * fx;
                out[(ch * nh + oy) * nw + ox] = a * (1.0 - fy) + b * fy;
            }
        }
    }
    out
}

fn static_mask(d: &Detection, w: usize, h: usize) -> Option<(Rect, Vec<bool>)> {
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
        let rect = clamp_even((x0, y0, x1, y1), w, h);
        let (rw, rh) = (rect.2.saturating_sub(rect.0), rect.3.saturating_sub(rect.1));
        if rw == 0 || rh == 0 {
            return None;
        }
        let mut mask = vec![false; rw * rh];
        for &idx in &d.pixels {
            let (x, y) = (idx % w, idx / w);
            if x >= rect.0 && x < rect.2 && y >= rect.1 && y < rect.3 {
                mask[(y - rect.1) * rw + (x - rect.0)] = true;
            }
        }
        return Some((rect, mask));
    }
    // Fallback to bbox (supports manually supplied detections without pixel lists or scaled frames).
    let scaled = scale_rect(d.bbox, d.frame, (w, h));
    let rect = clamp_even(scaled, w, h);
    let (rw, rh) = (rect.2.saturating_sub(rect.0), rect.3.saturating_sub(rect.1));
    if rw == 0 || rh == 0 {
        return None;
    }
    Some((rect, vec![true; rw * rh]))
}

fn collect_spans(d: &Detection, w: usize, h: usize, out: &mut Vec<(f64, f64, Rect)>) {
    let mut heights: Vec<usize> = d
        .spans
        .iter()
        .map(|s| {
            let b = scale_rect(s.bbox, d.frame, (w, h));
            b.3.saturating_sub(b.1)
        })
        .collect();
    let usual = if heights.is_empty() {
        0
    } else {
        *heights.select_nth_unstable(d.spans.len() / 2).1
    };
    for s in &d.spans {
        let b = scale_rect(s.bbox, d.frame, (w, h));
        let line = b.3.saturating_sub(b.1);
        // Tight shadow/outline pad (about 20% of line height + 4 px at 1080p); SmoothOptions::expand
        // and feather handle the rounded softening cleanly without over-swallowing nearby objects.
        let pad = line.max(usual) / 5 + SmoothOptions::scale_px(2, h);
        let padded = (
            b.0.saturating_sub(pad),
            b.1.saturating_sub(pad),
            (b.2 + pad).min(w),
            (b.3 + pad).min(h),
        );
        let rect = clamp_even(padded, w, h);
        if rect.2 > rect.0 && rect.3 > rect.1 {
            out.push((s.start, s.end, rect));
        }
    }
}

fn merge_concurrent_spans(spans: &mut [(f64, f64, Rect)]) {
    let mut grew = true;
    while grew {
        grew = false;
        for a in 0..spans.len() {
            for b in 0..spans.len() {
                let (sa, sb) = (spans[a], spans[b]);
                let shared = sa.1.min(sb.1) - sa.0.max(sb.0);
                let together = shared > 0.5 * (sa.1 - sa.0).min(sb.1 - sb.0);
                if together && touches(sa.2, sb.2) && union(sa.2, sb.2) != sa.2 {
                    spans[a].2 = union(sa.2, sb.2);
                    grew = true;
                }
            }
        }
    }
}

fn scale_rect(b: Rect, from: (usize, usize), to: (usize, usize)) -> Rect {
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

fn clamp_even((x0, y0, x1, y1): Rect, w: usize, h: usize) -> Rect {
    let ew = w & !1;
    let eh = h & !1;
    let nx0 = (x0 & !1).min(ew);
    let ny0 = (y0 & !1).min(eh);
    let nx1 = ((x1 + 1) & !1).min(ew);
    let ny1 = ((y1 + 1) & !1).min(eh);
    (nx0, ny0, nx1, ny1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Kind, Span, Time};

    #[test]
    fn distance_transform_matches_the_nearest_seed() {
        let (w, h) = (3usize, 4usize);
        for bits in 0..(1 << (w * h)) {
            let mask: Vec<_> = (0..w * h).map(|i| bits & (1 << i) != 0).collect();
            for (i, distance) in edt_sq(&mask, w, h).into_iter().enumerate() {
                let expected = (0..mask.len())
                    .filter(|&j| mask[j])
                    .map(|j| (i % w).abs_diff(j % w).pow(2) + (i / w).abs_diff(j / w).pow(2))
                    .min()
                    .map_or(1e20, |sq| sq as f32);
                assert_eq!(distance, expected, "pixel {i}, mask {bits:b}");
            }
        }
    }

    fn solid_frame(w: usize, h: usize, y_val: u8, u_val: u8, v_val: u8, pts_s: f64) -> Frame {
        let mut uv = vec![0u8; w * h / 2];
        for px in uv.as_chunks_mut::<2>().0 {
            px[0] = u_val;
            px[1] = v_val;
        }
        Frame {
            pts: Time {
                value: (pts_s * 30.0).round() as i64,
                scale: 30,
            },
            w,
            h,
            y: vec![y_val; w * h],
            uv,
        }
    }

    #[test]
    fn smooth_fill_erases_bright_text_and_leaves_outside_untouched() {
        let (w, h) = (320, 180);
        let mut f = solid_frame(w, h, 70, 110, 145, 1.0);
        // Paint bright white "subtitle" rectangle at (100..220, 130..150)
        for y in 130..150 {
            for x in 100..220 {
                f.y[y * w + x] = 250;
            }
        }
        let d = Detection {
            kind: Kind::Subs,
            id: "subs1".into(),
            hash: "1111".into(),
            text: "hello".into(),
            bbox: (100, 130, 220, 150),
            frame: (w, h),
            pixels: vec![],
            spans: vec![Span {
                opaque: false,
                start: 0.5,
                end: 2.0,
                bbox: (100, 130, 220, 150),
            }],
            manual: false,
        };
        let mut rem = SmoothRemover::fit((w, h), &[&d], SmoothOptions::default()).unwrap();
        rem.apply(&mut f);

        // Inside the text box: bright white letters must be completely gone (back to ~70).
        for y in 132..148 {
            for x in 104..216 {
                assert!(
                    (f.y[y * w + x] as i32 - 70).abs() <= 2,
                    "text leaked at ({x},{y}): {}",
                    f.y[y * w + x]
                );
            }
        }
        // Far outside the feather ring: untouched byte-for-byte.
        assert_eq!(f.y[10 * w + 10], 70);
        assert_eq!(f.uv[5 * w + 10], 110);
        assert_eq!(f.uv[5 * w + 11], 145);
    }

    #[test]
    fn smooth_queue_damps_single_frame_border_flash() {
        let (w, h) = (320, 180);
        let d = Detection {
            kind: Kind::Logo,
            id: "logo1".into(),
            hash: "2222".into(),
            text: "LOGO".into(),
            bbox: (120, 70, 200, 110),
            frame: (w, h),
            pixels: vec![],
            spans: vec![],
            manual: false,
        };
        let rem = SmoothRemover::fit(
            (w, h),
            &[&d],
            SmoothOptions {
                temporal_radius: 2,
                ..Default::default()
            },
        )
        .unwrap();
        let mut q = SmoothQueue::new(rem);

        let mut outs = Vec::new();
        for i in 0..5 {
            // Frame 2 has a sudden bright flash across the frame (simulating a bright reflection/pebble).
            let bg = if i == 2 { 220 } else { 60 };
            let mut f = solid_frame(w, h, bg, 128, 128, i as f64 / 30.0);
            for y in 70..110 {
                for x in 120..200 {
                    f.y[y * w + x] = 255;
                }
            }
            if let Some(out) = q.push(f) {
                outs.push(out);
            }
        }
        outs.extend(q.flush());
        assert_eq!(outs.len(), 5);

        // On frame 2, temporal averaging must damp the 220 spike strongly toward the ~60 neighbors:
        // expected ≈ 0.32 * 220 + 0.68 * 60 = 111.2 (much lower than 220!).
        let center_y = outs[2].y[90 * w + 160];
        assert!(
            center_y < 130 && center_y > 90,
            "expected damped spike ~111, got {center_y}"
        );
    }

    #[test]
    fn texture_fill_erases_text_and_transfers_clean_surface_detail() {
        let (w, h) = (320, 180);
        let mut f = solid_frame(w, h, 100, 128, 128, 1.0);
        // Add subtle gravel-like variation outside the box
        for y in 0..h {
            for x in 0..w {
                let jitter = if (x / 4 + y / 4) % 2 == 0 {
                    16i32
                } else {
                    -16i32
                };
                f.y[y * w + x] = (100 + jitter) as u8;
            }
        }
        // Paint bright white subtitle in (100..220, 130..150)
        for y in 130..150 {
            for x in 100..220 {
                f.y[y * w + x] = 250;
            }
        }
        let mask = vec![true; 120 * 20];
        texture_fill_region(
            &mut f,
            (100, 130, 220, 150),
            &mask,
            SmoothOptions::default(),
        );

        // Bright white text must be completely gone (average back near ~100, never near 250)
        let mut vals = Vec::new();
        for y in 132..148 {
            for x in 104..216 {
                let v = f.y[y * w + x];
                assert!(v < 160, "text leaked at ({x},{y}): {v}");
                vals.push(v as f32);
            }
        }
        let mean = vals.iter().sum::<f32>() / vals.len() as f32;
        assert!((mean - 100.0).abs() < 8.0, "expected mean ~100, got {mean}");
        // Should retain non-zero surface variation (not completely flat!)
        let var = vals.iter().map(|v| (v - mean).powi(2)).sum::<f32>() / vals.len() as f32;
        assert!(
            var > 1.0,
            "expected transferred surface texture variance > 1, got {var}"
        );
    }
}
