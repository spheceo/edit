//! Logos and watermarks: overlays that stay in the same place for the whole video.
//!
//! Each detection is learned on its own (logos can differ in colour), then:
//! - **See-through** overlays are undone with math (below): the real picture is recovered.
//! - **Solid** overlays hide the picture completely, so they are filled from the closest
//!   uncovered pixels around the overlay in the same frame.
//!
//! A semi-transparent overlay blends with the real picture, per pixel:
//!
//! ```text
//! seen = a * real + b        where a = 1 - opacity, b = opacity * overlay colour
//! ```
//!
//! Learn `a` and `b` for every covered pixel from frames sampled across the video, then
//! undo it in every frame: `real = (seen - b) / a`. Nothing is invented; the real picture
//! still shows through the overlay and is recovered from it.
//!
//! Learning compares what's seen with a guess of the real value, taken from the closest
//! uncovered pixels around the overlay. It happens in two steps:
//! 1. A shared model: one overlay colour for the whole overlay, one opacity per pixel.
//! 2. A per-pixel model (own colour too, e.g. a dark outline around white text), trusted
//!    only where the background behind the pixel actually changed over the video. Where it
//!    never changed, time can't tell overlay from scene, so the shared model is kept.
//!
//! An overlay counts as solid when its most opaque pixels reach `OPAQUE`.

use crate::mask::{chroma_mask, grow_set};
use crate::{Detection, Frame};

/// Closest uncovered pixel search distance, in luma pixels.
const SEARCH: usize = 20;
/// How far to search for clean pixels to fill a solid overlay from, in luma pixels.
const FILL_SEARCH: usize = 200;
/// How strongly the per-pixel opacity leans on the shared one (in units of guess variance).
const OPACITY_PRIOR: f32 = 60.0;
/// Background variance at which a pixel trusts its own fit and the shared model equally.
const STATIC_PRIOR: f32 = 40.0;
/// An overlay whose most-opaque tenth reaches this is solid: filled instead of undone.
const OPAQUE: f32 = 0.8;
/// How far beyond a solid overlay's mask to look for its soft fringe.
const FRINGE: usize = 4;
/// A fringe pixel must have moved at least this share of the way from the scene's colour
/// toward the overlay's.
const FRINGE_SHARE: f32 = 0.3;
/// Smoothing passes over a solid overlay's fill.
const RELAX_STEPS: usize = 12;
/// How many times the fringe may grow outward.
const FRINGE_ROUNDS: usize = 3;
/// How far past the fringe ring to sample the scene's colour from.
const SCENE_RING: usize = 4;

/// Learned static overlays, ready to be removed from frames (in any order, in parallel).
pub struct Remover {
    overlays: Vec<Overlay>,
}

/// One learned overlay.
struct Overlay {
    w: usize,
    /// True when the overlay is genuinely semi-transparent and math un-blending provably
    /// reduced its visibility against surrounding clean pixels (not solid/opaque, not starved
    /// of motion variance). `Method::Auto` falls back to neural inpainting when this is false.
    clean_translucent: bool,
    /// Luma: covered pixels, their `seen = a * real + b` model, and (if opaque) the
    /// neighbours to fill from.
    y_idx: Vec<usize>,
    y_a: Vec<f32>,
    y_b: Vec<f32>,
    y_fill: Vec<Option<Neighbours>>,
    /// Chroma: covered pixels, their opacity, the overlay's Cb/Cr colour, and fill neighbours.
    uv_idx: Vec<usize>,
    uv_alpha: Vec<f32>,
    overlay_uv: [f32; 2],
    uv_fill: Vec<Option<Neighbours>>,
    /// Filled pixels and their 4 neighbours (luma, and chroma pair indices), for smoothing.
    y_relax: Vec<(usize, [usize; 4])>,
    uv_relax: Vec<(usize, [usize; 4])>,
    /// Region around the covered pixels (x0, y0, x1, y1), for the speckle filter.
    bbox: (usize, usize, usize, usize),
}

/// Closest uncovered pixels around a covered one, as (index, 1 / distance).
type Neighbours = Vec<(usize, f32)>;

/// (seen, guess) pairs for one pixel across the sampled frames.
type Samples = Vec<(f32, f32)>;

impl Remover {
    /// Learn the overlays covering `detections` from frames sampled across the video.
    pub fn fit(frames: &[Frame], detections: &[&Detection]) -> Remover {
        let Some(first) = frames.first() else {
            return Remover { overlays: vec![] };
        };
        let (w, h) = (first.w, first.h);
        // Neighbours are never taken from any overlay, not just the one being learned.
        let mut blocked = vec![false; w * h];
        for d in detections {
            for &i in &d.pixels {
                if let Some(b) = blocked.get_mut(i) {
                    *b = true;
                }
            }
        }
        let overlays = detections
            .iter()
            .filter(|d| d.spans.is_empty())
            .map(|d| Overlay::fit(frames, &d.pixels, &blocked))
            .collect();
        Remover { overlays }
    }

    /// Whether every learned overlay here is a cleanly-solvable translucent watermark (not an
    /// opaque label or heavy/low-motion overlay that `a1-lumen` should handle instead).
    pub fn is_clean_translucent(&self) -> bool {
        !self.overlays.is_empty() && self.overlays.iter().all(|o| o.clean_translucent)
    }

    /// Remove the static overlays from one frame, in place.
    pub fn apply(&self, f: &mut Frame) {
        for o in &self.overlays {
            o.apply(f);
        }
    }
}

impl Overlay {
    /// Learn one overlay. A solid one also takes in its soft fringe (pixels next to the mask
    /// that look more like the overlay than like the scene around them), then is learned
    /// again: unmasked fringe would otherwise feed the overlay's colour into the fill.
    fn fit(frames: &[Frame], pixels: &[usize], blocked: &[bool]) -> Overlay {
        let (overlay, colour) = Self::fit_once(frames, pixels, blocked);
        let Some(colour) = colour else { return overlay };
        // Grow through logo-coloured pixels a few rounds, so the fringe can follow a letter's
        // edge however far the detection mask was cut short (OCR boxes can sit off the text).
        let (mut all, mut blocked) = (pixels.to_vec(), blocked.to_vec());
        for _ in 0..FRINGE_ROUNDS {
            let fringe = fringe(frames, &all, &blocked, colour);
            if fringe.is_empty() {
                break;
            }
            for &i in &fringe {
                blocked[i] = true;
            }
            all.extend(fringe);
        }
        if all.len() == pixels.len() {
            return overlay;
        }
        Self::fit_once(frames, &all, &blocked).0
    }

    /// One fit: the overlay, and its colour (Y, Cb, Cr) if it's solid.
    fn fit_once(
        frames: &[Frame],
        pixels: &[usize],
        blocked: &[bool],
    ) -> (Overlay, Option<[f32; 3]>) {
        let (w, h) = (frames[0].w, frames[0].h);
        let (cw, ch) = (w / 2, h / 2);

        let mut covered = vec![false; w * h];
        for &i in pixels {
            if let Some(c) = covered.get_mut(i) {
                *c = true;
            }
        }
        let y_idx: Vec<usize> = (0..w * h).filter(|&i| covered[i]).collect();
        let uv_covered = chroma_mask(&covered, w, h);
        let uv_idx: Vec<usize> = (0..cw * ch).filter(|&i| uv_covered[i]).collect();

        // Scale neighbour search radius with frame height so thick 1080p strokes reach clean pixels.
        let scale = (h as f64 / 540.0).max(1.0);
        let search = ((SEARCH as f64 * scale).round() as usize).max(SEARCH);
        let fill_search = ((FILL_SEARCH as f64 * scale).round() as usize).max(FILL_SEARCH);

        // Guess the real value under each covered pixel from its closest uncovered neighbours.
        let y_nb = neighbours(blocked, w, h, &y_idx, search);
        let uv_nb = neighbours(&chroma_mask(blocked, w, h), cw, ch, &uv_idx, search / 2);
        let mut ys = vec![Samples::new(); y_idx.len()];
        let mut us = vec![Samples::new(); uv_idx.len()];
        let mut vs = vec![Samples::new(); uv_idx.len()];
        for f in frames {
            for (k, &i) in y_idx.iter().enumerate() {
                if let Some(g) = blend(&y_nb[k], |j| f.y[j]) {
                    ys[k].push((f.y[i] as f32, g));
                }
            }
            for (k, &i) in uv_idx.iter().enumerate() {
                if let Some(g) = blend(&uv_nb[k], |j| f.uv[2 * j]) {
                    us[k].push((f.uv[2 * i] as f32, g));
                }
                if let Some(g) = blend(&uv_nb[k], |j| f.uv[2 * j + 1]) {
                    vs[k].push((f.uv[2 * i + 1] as f32, g));
                }
            }
        }

        // Shared model: alternate opacity-per-pixel given the colour, and colour given opacity.
        // Start from the overlay's own colour: what's seen where it differs most from the guess.
        let mut overlay_y = starting_colour(&ys).unwrap_or(235.0);
        let mut alpha = vec![0f32; y_idx.len()];
        for _ in 0..4 {
            for (k, s) in ys.iter().enumerate() {
                let (num, den) = s.iter().fold((0.0, 0.0), |(n, d), &(seen, g)| {
                    (
                        n + (seen - g) * (overlay_y - g),
                        d + (overlay_y - g).powi(2),
                    )
                });
                alpha[k] = if den > 0.0 {
                    (num / den).clamp(0.0, 0.85)
                } else {
                    0.0
                };
            }
            overlay_y = colour(&ys, &alpha).unwrap_or(overlay_y);
        }

        // Per-pixel model, trusted in proportion to how much the background changed.
        let (mut y_a, mut y_b) = (Vec::with_capacity(ys.len()), Vec::with_capacity(ys.len()));
        for (s, &al) in ys.iter().zip(&alpha) {
            let (a0, b0) = (1.0 - al, al * overlay_y);
            let n = s.len() as f32;
            if n < 2.0 {
                y_a.push(a0);
                y_b.push(b0);
                continue;
            }
            let mx = s.iter().map(|p| p.1).sum::<f32>() / n;
            let my = s.iter().map(|p| p.0).sum::<f32>() / n;
            let var = s.iter().map(|p| (p.1 - mx).powi(2)).sum::<f32>() / n;
            let cov = s.iter().map(|p| (p.1 - mx) * (p.0 - my)).sum::<f32>() / n;
            let a = ((cov + OPACITY_PRIOR * a0) / (var + OPACITY_PRIOR)).clamp(0.3, 1.0);
            let trust = var / (var + STATIC_PRIOR);
            y_a.push(trust * a + (1.0 - trust) * a0);
            y_b.push(trust * (my - a * mx) + (1.0 - trust) * b0);
        }

        // Chroma uses the average opacity of the 2x2 luma pixels it covers.
        let mut alpha_at = vec![0f32; w * h];
        for (&i, &al) in y_idx.iter().zip(&alpha) {
            alpha_at[i] = al;
        }
        let uv_alpha: Vec<f32> = uv_idx
            .iter()
            .map(|&i| {
                let j = (i / cw) * 2 * w + (i % cw) * 2;
                (alpha_at[j] + alpha_at[j + 1] + alpha_at[j + w] + alpha_at[j + w + 1]) / 4.0
            })
            .collect();
        let overlay_uv = [
            colour(&us, &uv_alpha).unwrap_or(128.0),
            colour(&vs, &uv_alpha).unwrap_or(128.0),
        ];

        let xs = y_idx.iter().map(|&i| i % w);
        let rows = y_idx.iter().map(|&i| i / w);
        let bbox = (
            xs.clone().min().unwrap_or(1).max(1) - 1,
            rows.clone().min().unwrap_or(1).max(1) - 1,
            (xs.max().unwrap_or(0) + 2).min(w),
            (rows.max().unwrap_or(0) + 2).min(h),
        );

        // A solid overlay (its core is opaque) is filled from neighbours everywhere, soft edges
        // included: undoing barely-visible edge pixels only magnifies noise into speckles.
        let mut sorted = alpha.clone();
        sorted.sort_by(f32::total_cmp);
        let p90_alpha = sorted.get(sorted.len() * 9 / 10).copied().unwrap_or(0.0);
        let solid = p90_alpha >= OPAQUE;

        // Self-check whether pure-math un-blending actually recovers this overlay cleanly:
        // must be translucent (not solid/heavy), have clean neighbour coverage + background motion
        // variance across sample frames, and materially reduce residual error against neighbours.
        let mut with_nb = 0usize;
        let mut with_motion = 0usize;
        let mut before_err = 0.0f64;
        let mut after_err = 0.0f64;
        let mut err_samples = 0usize;
        for (k, s) in ys.iter().enumerate() {
            if !s.is_empty() {
                with_nb += 1;
            }
            if s.len() >= 4 {
                let n = s.len() as f32;
                let mx = s.iter().map(|p| p.1).sum::<f32>() / n;
                let var = s.iter().map(|p| (p.1 - mx).powi(2)).sum::<f32>() / n;
                if var >= 120.0 {
                    with_motion += 1;
                }
                if alpha[k] >= 0.08 {
                    let (a, b) = (y_a[k], y_b[k]);
                    for &(seen, guess) in s {
                        let rec = ((seen - b) / a).clamp(0.0, 255.0);
                        before_err += f64::from((seen - guess).abs());
                        after_err += f64::from((rec - guess).abs());
                        err_samples += 1;
                    }
                }
            }
        }
        let n_px = ys.len().max(1);
        let nb_share = with_nb as f32 / n_px as f32;
        let motion_share = with_motion as f32 / n_px as f32;
        let mean_after = if err_samples > 0 {
            after_err / err_samples as f64
        } else {
            999.0
        };
        let improved = err_samples > 0 && after_err < before_err * 0.65 && mean_after < 14.0;
        let clean_translucent = !solid
            && (0.08..=0.60).contains(&p90_alpha)
            && nb_share >= 0.85
            && motion_share >= 0.65
            && improved;

        // Fill neighbours are searched much further than guess neighbours: deep inside a big
        // solid block (thick letters, lines merged together) the nearest clean pixel can be far.
        let fill = |nb: Vec<Neighbours>| -> Vec<Option<Neighbours>> {
            nb.into_iter()
                .map(|n| (solid && n.len() >= 2).then_some(n))
                .collect()
        };
        let (y_fill, uv_fill) = if solid {
            let uv_blocked = chroma_mask(blocked, w, h);
            (
                fill(neighbours(blocked, w, h, &y_idx, fill_search)),
                fill(neighbours(&uv_blocked, cw, ch, &uv_idx, fill_search / 2)),
            )
        } else {
            (vec![None; y_idx.len()], vec![None; uv_idx.len()])
        };

        let relax = |idx: &[usize],
                     fill: &[Option<Neighbours>],
                     pw: usize,
                     ph: usize|
         -> Vec<(usize, [usize; 4])> {
            idx.iter()
                .zip(fill)
                .filter(|(i, f)| {
                    f.is_some()
                        && **i % pw > 0
                        && **i % pw + 1 < pw
                        && **i / pw > 0
                        && **i / pw + 1 < ph
                })
                .map(|(&i, _)| (i, [i - 1, i + 1, i - pw, i + pw]))
                .collect()
        };
        let (y_relax, uv_relax) = (
            relax(&y_idx, &y_fill, w, h),
            relax(&uv_idx, &uv_fill, cw, ch),
        );
        let colour = solid.then_some([overlay_y, overlay_uv[0], overlay_uv[1]]);
        (
            Overlay {
                w,
                clean_translucent,
                y_idx,
                y_a,
                y_b,
                y_fill,
                uv_idx,
                uv_alpha,
                overlay_uv,
                uv_fill,
                y_relax,
                uv_relax,
                bbox,
            },
            colour,
        )
    }

    fn apply(&self, f: &mut Frame) {
        let clamp = |v: f32| v.round().clamp(0.0, 255.0) as u8;
        for (k, &i) in self.y_idx.iter().enumerate() {
            f.y[i] = match &self.y_fill[k] {
                Some(nb) => clamp(blend(nb, |j| f.y[j]).unwrap_or_default()),
                None => clamp((f.y[i] as f32 - self.y_b[k]) / self.y_a[k]),
            };
        }
        for (k, &i) in self.uv_idx.iter().enumerate() {
            let al = self.uv_alpha[k];
            for c in 0..2 {
                f.uv[2 * i + c] = match &self.uv_fill[k] {
                    Some(nb) => clamp(blend(nb, |j| f.uv[2 * j + c]).unwrap_or_default()),
                    None => clamp((f.uv[2 * i + c] as f32 - al * self.overlay_uv[c]) / (1.0 - al)),
                };
            }
        }
        // Smooth the fill: each filled pixel becomes the average of its 4 neighbours, a few
        // times over. Turns the straight streaks of 8-direction filling into smooth blends.
        let average = |v: [u8; 4]| ((v.iter().map(|&x| x as u16).sum::<u16>() + 2) / 4) as u8;
        for _ in 0..RELAX_STEPS {
            for &(i, n) in &self.y_relax {
                f.y[i] = average(n.map(|j| f.y[j]));
            }
            for &(i, n) in &self.uv_relax {
                for c in 0..2 {
                    f.uv[2 * i + c] = average(n.map(|j| f.uv[2 * j + c]));
                }
            }
        }
        self.despeckle(f);
    }

    /// 3x3 median over the repaired luma pixels, reading from a copy of just that region.
    fn despeckle(&self, f: &mut Frame) {
        let (x0, y0, x1, y1) = self.bbox;
        let sw = x1 - x0;
        let strip: Vec<u8> = (y0..y1)
            .flat_map(|y| &f.y[y * self.w + x0..y * self.w + x1])
            .copied()
            .collect();
        for &i in &self.y_idx {
            let (x, y) = (i % self.w, i / self.w);
            if x <= x0 || y <= y0 || x + 1 >= x1 || y + 1 >= y1 {
                continue;
            }
            let (sx, sy) = (x - x0, y - y0);
            let mut v = [0u8; 9];
            for (n, slot) in v.iter_mut().enumerate() {
                *slot = strip[(sy + n / 3 - 1) * sw + sx + n % 3 - 1];
            }
            f.y[i] = *v.select_nth_unstable(4).1;
        }
    }
}

/// Pixels within `FRINGE` of a solid overlay's mask whose median colour has moved at least
/// `FRINGE_SHARE` of the way from the scene around them toward the overlay's colour.
fn fringe(frames: &[Frame], pixels: &[usize], blocked: &[bool], colour: [f32; 3]) -> Vec<usize> {
    let (w, h) = (frames[0].w, frames[0].h);
    // Medians are needed for the fringe ring and the scene just beyond it.
    let near = grow_set(pixels, w, h, 2 * FRINGE + SCENE_RING);
    let candidates: Vec<usize> = grow_set(pixels, w, h, FRINGE)
        .into_iter()
        .filter(|&i| !blocked[i])
        .collect();

    // Median colour of every pixel involved.
    let mut median = vec![[0f32; 3]; w * h];
    let mut column = Vec::with_capacity(frames.len());
    for &i in &near {
        let c = (i / w / 2) * w + (i % w) / 2 * 2;
        for (k, plane) in [(0, i), (1, c), (2, c + 1)] {
            column.clear();
            column.extend(
                frames
                    .iter()
                    .map(|f| if k == 0 { f.y[plane] } else { f.uv[plane] }),
            );
            let mid = column.len() / 2;
            median[i][k] = *column.select_nth_unstable(mid).1 as f32;
        }
    }
    let is_candidate = {
        let mut m = vec![false; w * h];
        for &i in &candidates {
            m[i] = true;
        }
        m
    };
    candidates
        .iter()
        .copied()
        .filter(|&i| {
            // Scene colour: average median of nearby pixels that are neither mask nor fringe
            // candidates, so the window must reach past the fringe ring.
            let (x, y) = (i % w, i / w);
            let r = FRINGE + SCENE_RING;
            let mut scene = [0f32; 3];
            let mut n = 0.0;
            for yy in y.saturating_sub(r)..(y + r + 1).min(h) {
                for xx in x.saturating_sub(r)..(x + r + 1).min(w) {
                    let j = yy * w + xx;
                    if !blocked[j] && !is_candidate[j] {
                        for k in 0..3 {
                            scene[k] += median[j][k];
                        }
                        n += 1.0;
                    }
                }
            }
            // How far this pixel has moved from the scene's colour toward the overlay's (0 = pure
            // scene, 1 = pure overlay). Soft edges are blends, so even 30% means "overlay here".
            let scene = scene.map(|v| v / n);
            let weight = [1.0, 2.0, 2.0];
            let (mut along, mut length) = (0.0, 0.0);
            for k in 0..3 {
                along += weight[k] * (median[i][k] - scene[k]) * (colour[k] - scene[k]);
                length += weight[k] * (colour[k] - scene[k]).powi(2);
            }
            n > 0.0 && length > 0.0 && along / length >= FRINGE_SHARE
        })
        .collect()
}

/// For each covered pixel, the closest uncovered pixel in each of 8 directions (up to
/// `max` away), as (index, 1 / distance).
fn neighbours(covered: &[bool], w: usize, h: usize, idx: &[usize], max: usize) -> Vec<Neighbours> {
    const DIRS: [(isize, isize); 8] = [
        (1, 0),
        (-1, 0),
        (0, 1),
        (0, -1),
        (1, 1),
        (1, -1),
        (-1, 1),
        (-1, -1),
    ];
    idx.iter()
        .map(|&i| {
            let (x, y) = ((i % w) as isize, (i / w) as isize);
            DIRS.iter()
                .filter_map(|&(dx, dy)| {
                    (1..=max as isize).find_map(|s| {
                        let (xx, yy) = (x + dx * s, y + dy * s);
                        if xx < 0 || yy < 0 || xx >= w as isize || yy >= h as isize {
                            return Some(None);
                        }
                        let j = yy as usize * w + xx as usize;
                        let dist = ((dx * dx + dy * dy) as f32).sqrt() * s as f32;
                        (!covered[j]).then_some(Some((j, 1.0 / dist)))
                    })?
                })
                .collect()
        })
        .collect()
}

/// Inverse-distance blend of neighbour values; None with fewer than 2 neighbours.
fn blend(nb: &[(usize, f32)], value: impl Fn(usize) -> u8) -> Option<f32> {
    (nb.len() >= 2).then(|| {
        let (sum, weight) = nb.iter().fold((0.0, 0.0), |(s, wt), &(j, inv)| {
            (s + value(j) as f32 * inv, wt + inv)
        });
        sum / weight
    })
}

/// Average seen value over the fifth of pixels that differ most from their guess: those
/// are mostly overlay, so this is close to the overlay's colour (dark, light or coloured).
fn starting_colour(samples: &[Samples]) -> Option<f32> {
    let mut gaps: Vec<(f32, f32)> = samples
        .iter()
        .filter(|s| !s.is_empty())
        .map(|s| {
            let n = s.len() as f32;
            let (seen, guess) = s.iter().fold((0.0, 0.0), |(a, b), p| (a + p.0, b + p.1));
            ((seen - guess).abs() / n, seen / n)
        })
        .collect();
    gaps.sort_by(|a, b| b.0.total_cmp(&a.0));
    let top = &gaps[..gaps.len().div_ceil(5)];
    (!top.is_empty()).then(|| top.iter().map(|g| g.1).sum::<f32>() / top.len() as f32)
}

/// Best single overlay colour for a plane, given each pixel's opacity.
fn colour(samples: &[Samples], alpha: &[f32]) -> Option<f32> {
    let (mut num, mut den) = (0f64, 0f64);
    for (s, &a) in samples.iter().zip(alpha).filter(|(_, a)| **a >= 0.05) {
        for &(seen, g) in s {
            num += (a * (seen - (1.0 - a) * g)) as f64;
            den += (a * a) as f64;
        }
    }
    (den > 0.0).then(|| (num / den).clamp(0.0, 255.0) as f32)
}
