//! A see-through watermark that moves (#80, Dec 5): a translucent police-cap logo, ~17% × 20% of
//! the frame, wandering over the whole of 5z2se's m9 for 37 minutes, boxed by hand second by
//! second. Every fill left a patch the size of the logo (the model a dark smear, smooth a soft
//! block, texture a tiled pattern) and `=math` did nothing on a hand box. The picture is still
//! there under a see-through mark, so it can be taken back exactly as for a static logo
//! (`overlays/alpha.rs`): `seen = (1 - a) * real + a * colour`, undone per pixel.
//!
//! Learning `a` (the mark's opacity, per pixel of the mark) and its colour needs the mark at the
//! same place in many frames with different scenes behind it. A moving mark gives exactly that:
//! cropped where it is in each sampled frame, every crop has the mark at the same spot over a
//! different piece of scene. Across the crops, a pixel the mark covers varies `(1 - a)` times as
//! much as the scene does (`a = 1 - spread / scene spread`), and its average sits `a` of the way
//! from the scene's average to the mark's colour; both estimates are combined. The hand boxes
//! are loose (a second of drift, ±10 px), so the crops are lined up on the mark itself first:
//! each is moved to where its fine detail best matches the mark's shape as learned so far, and
//! the shape learned again, a few rounds.
//!
//! In each frame the mark is found inside its box the same way, and undone where it's found.
//! A frame where the mark isn't clearly there (faded, off its box) is left alone: undoing a mark
//! that isn't there would darken the scene in its shape. A mark that's nearly opaque (`OPAQUE`),
//! or a fit that doesn't take it out of the crops it learned from, isn't `confident`: the
//! hand box uses its explicit fill instead.

use crate::{Frame, Gray};

type Rect = (usize, usize, usize, usize);

/// Fewest crops to learn a mark from.
const MIN_CROPS: usize = 10;
/// Opacity above which a pixel is filled rather than undone (as `overlays/alpha.rs`).
const MAX_ALPHA: f32 = 0.85;
/// A mark whose most opaque tenth reaches this is solid, not see-through.
const OPAQUE: f32 = 0.8;
/// Opacity below this is the scene, not the mark (what a pixel's spread varies by on its own).
const FLOOR: f32 = 0.08;
/// Radius of the blur whose difference is a crop's fine detail (what's lined up on).
const DETAIL_R: usize = 3;
/// How well a frame's detail must match the mark's to count as the mark being there, against
/// how well it matched in the crops it was learned from.
const PRESENT: f32 = 0.35;

struct Edge {
    pixel: u32,
    free: [u32; 8],
    count: u8,
}

/// A learned moving mark.
pub struct TrackedMark {
    /// Template size, luma px (the hand boxes' usual size).
    tw: usize,
    th: usize,
    /// Opacity per template pixel.
    alpha: Vec<f32>,
    /// The mark's colour (Y, Cb, Cr).
    colour: [f32; 3],
    /// Template pixels with fine detail to line up on: (dx, dy, weight).
    detail: Vec<(usize, usize, f32)>,
    /// Typical match of a lined-up crop, for `PRESENT`.
    typical_match: f32,
    /// Learned well enough to undo: see-through, and taken out of its own crops.
    pub confident: bool,
    /// Whether applying the mark below a pixel measured better than whole-pixel alignment.
    subpixel: bool,
    // Offsets into the original frame, relative to the registered template.
    edges: Vec<Edge>,
}

impl TrackedMark {
    /// Learn a mark from `frames` (sampled across the video) and the hand boxes it was in:
    /// `(start, end, box)` in these frames' pixels. `None` when too few frames fall in a box.
    pub fn fit(frames: &[Frame], boxes: &[(f64, f64, Rect)]) -> Option<TrackedMark> {
        Self::from_boxes(frames, boxes, false)
    }

    /// The automatic detector supplies corner-aligned boxes and has already
    /// verified that the bright ink varies with the scene beneath it.
    pub(crate) fn fit_strokes(frames: &[Frame], boxes: &[(f64, f64, Rect)]) -> Option<Self> {
        Self::from_boxes(frames, boxes, true)
    }

    fn from_boxes(frames: &[Frame], boxes: &[(f64, f64, Rect)], registered: bool) -> Option<Self> {
        let first = frames.first()?;
        let (w, h) = (first.w, first.h);
        if boxes.is_empty() {
            return None;
        }
        // The mark's size: the tightest boxes' (a box drawn round a second of drift is wider).
        let mut ws: Vec<usize> = boxes.iter().map(|b| b.2 .2 - b.2 .0).collect();
        let mut hs: Vec<usize> = boxes.iter().map(|b| b.2 .3 - b.2 .1).collect();
        ws.sort_unstable();
        hs.sort_unstable();
        let (tw, th) = (ws[ws.len() / 10], hs[hs.len() / 10]);
        if tw < 12 || th < 12 {
            return None;
        }
        let base = if registered { 3 } else { search_base(tw, th) };
        // Crops of each sampled frame in a box: (frame, where the mark would be were it
        // centred in its box, how far off it may be).
        let mut crops: Vec<(&Frame, (isize, isize), usize)> = vec![];
        for f in frames {
            let t = f.pts.seconds();
            if let Some(b) = boxes.iter().find(|b| t >= b.0 && t < b.1) {
                crops.push((f, centred(b.2, tw, th), slack(b.2, tw, th) + base));
            }
        }
        if crops.len() < MIN_CROPS {
            return None;
        }
        let mut mark = TrackedMark {
            tw,
            th,
            alpha: vec![0.0; tw * th],
            colour: [235.0, 128.0, 128.0],
            detail: vec![],
            typical_match: 0.0,
            confident: false,
            subpixel: false,
            edges: vec![],
        };
        // First from the tight boxes alone (their mark is about where its box is), then every
        // crop lined up on what that learned, and again.
        let as_float = |(x, y): (isize, isize)| (x as f32, y as f32);
        let tight: Vec<(&Frame, (f32, f32))> = crops
            .iter()
            .filter(|c| c.2 <= base + tw.min(th) / 8)
            .map(|c| (c.0, as_float(c.1)))
            .collect();
        let mut lined: Vec<(&Frame, (f32, f32))> = if tight.len() >= MIN_CROPS {
            tight
        } else {
            crops.iter().map(|c| (c.0, as_float(c.1))).collect()
        };
        for _ in 0..if registered { 2 } else { 4 } {
            mark.learn(&lined, w, h, registered);
            lined = crops
                .iter()
                .map(|c| {
                    (
                        c.0,
                        mark.locate_parts(c.0, c.1, c.2)
                            .map_or(as_float(c.1), |(o, _, _, _, _)| (o.0 as f32, o.1 as f32)),
                    )
                })
                .collect();
        }
        mark.learn(&lined, w, h, registered);
        if registered {
            mark.edges = mark.edge_samples(w);
        }
        // How well lined-up crops match, and whether undoing takes the mark out of them. Learn
        // at whole pixels first: that is the reliable alignment under compression noise. Then
        // compare whole- and sub-pixel undoing and use the finer placement only when it really
        // leaves less of the template, not merely because every noisy correlation peak bends a
        // little (#80).
        let mut matches = vec![];
        let mut before = 0f64;
        for &(f, o) in &lined {
            let nearest = (o.0.round() as isize, o.1.round() as isize);
            let seen = mark.score_at(f, nearest);
            matches.push(seen);
            before += f64::from(seen.max(0.0));
        }
        matches.sort_by(f32::total_cmp);
        mark.typical_match = matches[matches.len() / 2];
        let residual = |subpixel: bool| {
            let mut total = 0f64;
            for &(f, c_at, c_slack) in crops.iter() {
                let precise = mark
                    .locate_precise(f, c_at, c_slack)
                    .map_or((c_at.0 as f32, c_at.1 as f32), |(o, _)| o);
                let o = if subpixel {
                    precise
                } else {
                    (precise.0.round(), precise.1.round())
                };
                let nearest = (o.0.round() as isize, o.1.round() as isize);
                let mut g = (*f).clone();
                mark.undo(&mut g, o);
                let remaining = mark.score_at(&g, nearest);
                total += f64::from(if registered {
                    remaining.abs()
                } else {
                    remaining.max(0.)
                });
            }
            total
        };
        let after_sub = residual(true);
        let (after, subpixel) = if registered {
            // Even small fractional shifts of a sharp stroke leave opposite
            // light and dark outlines when the template is snapped to pixels.
            (after_sub, true)
        } else {
            let after_whole = residual(false);
            if after_sub < after_whole * 0.9 {
                (after_sub, true)
            } else {
                (after_whole, false)
            }
        };
        mark.subpixel = subpixel;
        let mut sorted = mark.alpha.clone();
        sorted.sort_by(f32::total_cmp);
        let p90 = sorted[sorted.len() * 9 / 10];
        let p99 = sorted[sorted.len() * 99 / 100];
        mark.confident = mark.typical_match > 0.0
            && (!registered || (mark.typical_match >= 0.25 && p99 < OPAQUE))
            && p99 >= 0.12
            && p90 < OPAQUE
            && before > 0.0
            && after < before * 0.35;
        Some(mark)
    }

    /// Learn opacity and colour from loose tracked boxes.
    fn learn_box(&mut self, crops: &[(&Frame, (f32, f32))], w: usize, h: usize) -> Vec<f32> {
        let (tw, th) = (self.tw, self.th);
        let n = crops.len() as f32;
        let mut sum = vec![0f32; tw * th];
        let mut sq = vec![0f32; tw * th];
        let mut cnt = vec![0f32; tw * th];
        let mut csum = vec![[0f32; 2]; tw * th];
        for &(f, (ox, oy)) in crops {
            for ty in 0..th {
                let y = oy + ty as f32;
                if y < -0.5 || y >= h as f32 - 0.5 {
                    continue;
                }
                for tx in 0..tw {
                    let x = ox + tx as f32;
                    if x < -0.5 || x >= w as f32 - 0.5 {
                        continue;
                    }
                    let v = sample_bilinear(&f.y, w, h, x, y);
                    let j = ty * tw + tx;
                    sum[j] += v;
                    sq[j] += v * v;
                    cnt[j] += 1.0;
                    let (xi, yi) = (
                        x.round().clamp(0.0, (w - 1) as f32) as usize,
                        y.round().clamp(0.0, (h - 1) as f32) as usize,
                    );
                    let c = (yi / 2) * w + (xi & !1);
                    csum[j][0] += f32::from(f.uv[c]);
                    csum[j][1] += f32::from(f.uv[c + 1]);
                }
            }
        }
        let mean: Vec<f32> = (0..tw * th).map(|j| sum[j] / cnt[j].max(1.0)).collect();
        let spread: Vec<f32> = (0..tw * th)
            .map(|j| {
                (sq[j] / cnt[j].max(1.0) - mean[j] * mean[j])
                    .max(0.0)
                    .sqrt()
            })
            .collect();
        // The scene's own spread and average: the pixels that vary most are the mark-free ones.
        let mut by_spread: Vec<usize> = (0..tw * th).filter(|&j| cnt[j] >= n * 0.8).collect();
        if by_spread.len() < 16 {
            return vec![0.; tw * th];
        }
        by_spread.sort_by(|&a, &b| spread[b].total_cmp(&spread[a]));
        let top = &by_spread[..(by_spread.len() / 5).max(8)];
        let scene_spread = top.iter().map(|&j| spread[j]).sum::<f32>() / top.len() as f32;
        let scene_mean = top.iter().map(|&j| mean[j]).sum::<f32>() / top.len() as f32;
        let scene_uv = [0, 1].map(|c| {
            top.iter()
                .map(|&j| csum[j][c] / cnt[j].max(1.0))
                .sum::<f32>()
                / top.len() as f32
        });
        if scene_spread < 4.0 {
            return vec![0.; tw * th];
        }
        let by_spread_alpha: Vec<f32> = spread
            .iter()
            .map(|&s| (1.0 - s / scene_spread).clamp(0.0, 0.95))
            .collect();
        // The scene's average behind each pixel: its mark-free neighbours' (a static mark's
        // pixels each have their own scene behind them; one level for all left a third of a
        // see-through box on, Dec 5).
        let free: Vec<bool> = by_spread_alpha.iter().map(|&a| a < 0.15).collect();
        let reach = (tw.min(th) / 6).max(6);
        let near_y = local_avg(&mean, &free, tw, th, reach, scene_mean);
        let near_u = local_avg(
            &(0..tw * th)
                .map(|j| csum[j][0] / cnt[j].max(1.0))
                .collect::<Vec<_>>(),
            &free,
            tw,
            th,
            reach,
            scene_uv[0],
        );
        let near_v = local_avg(
            &(0..tw * th)
                .map(|j| csum[j][1] / cnt[j].max(1.0))
                .collect::<Vec<_>>(),
            &free,
            tw,
            th,
            reach,
            scene_uv[1],
        );
        // The mark's colour: where it's clearly on, what its averages point to.
        let colour_of = |avg: &dyn Fn(usize) -> f32, scene: &[f32]| {
            let mut c: Vec<f32> = (0..tw * th)
                .filter(|&j| by_spread_alpha[j] >= 0.3)
                .map(|j| {
                    let a = by_spread_alpha[j];
                    (avg(j) - (1.0 - a) * scene[j]) / a
                })
                .collect();
            if c.len() < 8 {
                return None;
            }
            c.sort_by(f32::total_cmp);
            Some(c[c.len() / 2].clamp(0.0, 255.0))
        };
        let colour_y = colour_of(&|j| mean[j], &near_y).unwrap_or(self.colour[0]);
        let colour_u = colour_of(&|j| csum[j][0] / cnt[j].max(1.0), &near_u).unwrap_or(128.0);
        let colour_v = colour_of(&|j| csum[j][1] / cnt[j].max(1.0), &near_v).unwrap_or(128.0);
        self.colour = [colour_y, colour_u, colour_v];
        // From the averages too, weighted by how sure each is (the average's error is the
        // scene's spread over √n; the spread's ~1/√(2n) of itself).
        let alpha: Vec<f32> = (0..tw * th)
            .map(|j| {
                let a_spread = by_spread_alpha[j];
                let gap = colour_y - near_y[j];
                if gap.abs() < 20.0 {
                    return a_spread;
                }
                let a_mean = ((mean[j] - near_y[j]) / gap).clamp(0.0, 0.95);
                let var_mean = (scene_spread / gap).powi(2) / n;
                let var_spread = 1.0 / (2.0 * n);
                (a_mean / var_mean + a_spread / var_spread) / (1.0 / var_mean + 1.0 / var_spread)
            })
            .collect();
        // Settle the speckle: a pixel's opacity is its 3×3 median, and the scene's own wobble
        // (`FLOOR`) is no mark.
        let mut settled = vec![0f32; tw * th];
        for ty in 0..th {
            for tx in 0..tw {
                let mut v = [0f32; 9];
                let mut k = 0;
                for dy in [-1isize, 0, 1] {
                    for dx in [-1isize, 0, 1] {
                        let (x, y) = (
                            (tx as isize + dx).clamp(0, tw as isize - 1) as usize,
                            (ty as isize + dy).clamp(0, th as isize - 1) as usize,
                        );
                        v[k] = alpha[y * tw + x];
                        k += 1;
                    }
                }
                v.sort_by(f32::total_cmp);
                settled[ty * tw + tx] = if v[4] < FLOOR { 0.0 } else { v[4] };
            }
        }
        settled
    }

    /// Aligned lettering can move between a dark interior and a bright sky.
    /// Use nearby opposite pixels across each stroke as a background estimate.
    /// Use the median implied opacity across independent views to reject
    /// scene edges. White is 235 in the video range.
    fn strokes(&self, crops: &[(&Frame, (f32, f32))], w: usize, h: usize) -> Vec<f32> {
        let d = (self.th / 8).clamp(3, 18);
        const LIMIT: usize = 32;
        let mut samples = vec![[0u8; LIMIT]; self.tw * self.th];
        let mut counts = vec![0u8; self.tw * self.th];
        let n = crops.len().min(LIMIT);
        for i in 0..n {
            let (f, (x0, y0)) = crops[i * crops.len() / n];
            for ty in 0..self.th {
                let y = (y0.round() as isize + ty as isize) as usize;
                if y < d || y >= h - d {
                    continue;
                }
                for tx in 0..self.tw {
                    let x = (x0.round() as isize + tx as isize) as usize;
                    if x < d || x >= w - d {
                        continue;
                    }
                    let p = y * w + x;
                    // A single spacing can put the opposite pixel on the
                    // next letter. Use a range of spacings, ignoring a lone
                    // unusually dark pair (common on textured surfaces).
                    let (mut first, mut bg) = (255u8, 255u8);
                    for r in [d / 2, d, d * 3 / 2, d * 2, d * 3] {
                        if x < r || y < r || x >= w - r || y >= h - r {
                            continue;
                        }
                        for off in [r, r * w, r * (w - 1), r * (w + 1)] {
                            let v = f.y[p - off].max(f.y[p + off]);
                            bg = bg.min(first.max(v));
                            first = first.min(v);
                        }
                    }
                    if bg < 211 {
                        let j = ty * self.tw + tx;
                        samples[j][counts[j] as usize] =
                            (u16::from(f.y[p].saturating_sub(bg)) * 255 / u16::from(235 - bg))
                                .min(242) as u8;
                        counts[j] += 1;
                    }
                }
            }
        }
        samples
            .iter_mut()
            .zip(counts)
            .map(|(values, count)| {
                let len = count as usize;
                if len * 2 < n {
                    return 0.;
                }
                let a = *values[..len].select_nth_unstable(len / 2).1;
                if a < 17 {
                    0.
                } else {
                    f32::from(a) / 255.
                }
            })
            .collect()
    }

    fn learn(&mut self, crops: &[(&Frame, (f32, f32))], w: usize, h: usize, registered: bool) {
        let (tw, th) = (self.tw, self.th);
        self.alpha = if registered {
            self.strokes(crops, w, h)
        } else {
            self.learn_box(crops, w, h)
        };
        // Its fine detail, to line frames up on.
        let g = Gray {
            w: tw,
            h: th,
            px: self.alpha.iter().map(|&a| (a * 255.0) as u8).collect(),
        };
        let d = detail_gray(&g);
        let mut mags: Vec<f32> = d.iter().map(|v| v.abs()).collect();
        mags.sort_by(f32::total_cmp);
        let cut = mags[mags.len() * 4 / 5].max(2.0);
        self.detail = (0..tw * th)
            .filter(|&j| d[j].abs() >= cut)
            .map(|j| (j % tw, j / tw, d[j]))
            .collect();
        if registered && self.detail.len() > 1200 {
            // Spread the registration work across the whole template. This
            // limits the search cost only. The undo uses the full-resolution mask.
            self.detail = (0..1200)
                .map(|i| self.detail[i * self.detail.len() / 1200])
                .collect();
        }
    }

    /// How well `detail` (a frame's, `w` wide) matches the mark's with its top-left at `o`:
    /// normalised correlation over the mark's detailed pixels.
    fn score(&self, detail: &[f32], w: usize, o: (isize, isize)) -> f32 {
        let h = detail.len() / w.max(1);
        let (mut sxy, mut sxx, mut syy) = (0f32, 0f32, 0f32);
        for &(tx, ty, v) in &self.detail {
            let (x, y) = (o.0 + tx as isize, o.1 + ty as isize);
            if x < 0 || y < 0 || x >= w as isize || y >= h as isize {
                continue;
            }
            let f = detail[y as usize * w + x as usize];
            sxy += f * v;
            sxx += f * f;
            syy += v * v;
        }
        if sxx <= 0.0 || syy <= 0.0 {
            return 0.0;
        }
        sxy / (sxx * syy).sqrt()
    }

    // The score at one pose only needs the crop and its detail halo, even
    // when the containing frame is 4K.
    fn score_at(&self, f: &Frame, at: (isize, isize)) -> f32 {
        self.locate_parts(f, at, 0)
            .map_or(0., |(_, score, _, _, _)| score)
    }

    /// The integer search's pieces, kept for sub-pixel refinement: best absolute top-left, its
    /// score, the searched crop's detail, its width and its absolute origin.
    #[allow(clippy::type_complexity)]
    fn locate_parts(
        &self,
        f: &Frame,
        at: (isize, isize),
        search: usize,
    ) -> Option<((isize, isize), f32, Vec<f32>, usize, (isize, isize))> {
        if self.detail.is_empty() {
            return None;
        }
        // Only the part of the frame searched, for its detail.
        let s = search as isize;
        let (x0, y0) = (
            (at.0 - s - DETAIL_R as isize * 2).max(0),
            (at.1 - s - DETAIL_R as isize * 2).max(0),
        );
        let x1 = (at.0 + self.tw as isize + s + DETAIL_R as isize * 2).min(f.w as isize);
        let y1 = (at.1 + self.th as isize + s + DETAIL_R as isize * 2).min(f.h as isize);
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        let (cw, ch) = ((x1 - x0) as usize, (y1 - y0) as usize);
        let mut g = Gray {
            w: cw,
            h: ch,
            px: vec![0; cw * ch],
        };
        for y in 0..ch {
            let row = (y0 as usize + y) * f.w + x0 as usize;
            g.px[y * cw..(y + 1) * cw].copy_from_slice(&f.y[row..row + cw]);
        }
        let d = detail_gray(&g);
        if search == 0 {
            let score = self.score(&d, cw, (at.0 - x0, at.1 - y0));
            return Some((at, score, d, cw, (x0, y0)));
        }
        let mut best = ((at.0, at.1), f32::MIN);
        // Every other place first, then around the best.
        for dy in (-s..=s).step_by(2) {
            for dx in (-s..=s).step_by(2) {
                let o = (at.0 + dx - x0, at.1 + dy - y0);
                let sc = self.score(&d, cw, o);
                if sc > best.1 {
                    best = ((at.0 + dx, at.1 + dy), sc);
                }
            }
        }
        let c = best.0;
        for dy in -1..=1 {
            for dx in -1..=1 {
                let o = (c.0 + dx - x0, c.1 + dy - y0);
                let sc = self.score(&d, cw, o);
                if sc > best.1 {
                    best = ((c.0 + dx, c.1 + dy), sc);
                }
            }
        }
        Some((best.0, best.1, d, cw, (x0, y0)))
    }

    /// Where the mark is, refined below a pixel by the correlation peak's curvature. A whole-pixel
    /// offset leaves reverse-alpha unblending a few levels off on the mark's own pixels (#80); the
    /// peak is near-quadratic within a pixel, so its neighbours place it to a fraction of one.
    fn locate_precise(
        &self,
        f: &Frame,
        at: (isize, isize),
        search: usize,
    ) -> Option<((f32, f32), f32)> {
        let (best, score, detail, cw, origin) = self.locate_parts(f, at, search)?;
        let at_score = |x: isize, y: isize| self.score(&detail, cw, (x - origin.0, y - origin.1));
        let peak = |before: f32, centre: f32, after: f32| {
            let denom = before - 2.0 * centre + after;
            if denom.abs() < 1e-6 {
                0.0
            } else {
                (0.5 * (before - after) / denom).clamp(-0.5, 0.5)
            }
        };
        let dx = peak(
            at_score(best.0 - 1, best.1),
            score,
            at_score(best.0 + 1, best.1),
        );
        let dy = peak(
            at_score(best.0, best.1 - 1),
            score,
            at_score(best.0, best.1 + 1),
        );
        Some(((best.0 as f32 + dx, best.1 as f32 + dy), score))
    }

    /// Opacity at template coordinate `(x, y)`, linearly between its pixels.
    fn alpha_at(&self, x: f32, y: f32) -> f32 {
        if self.tw == 0 || self.th == 0 {
            return 0.0;
        }
        if x < 0.0 || y < 0.0 || x > (self.tw - 1) as f32 || y > (self.th - 1) as f32 {
            return 0.0;
        }
        let x = x.clamp(0.0, (self.tw - 1) as f32);
        let y = y.clamp(0.0, (self.th - 1) as f32);
        let (x0, y0) = (x.floor() as usize, y.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(self.tw - 1), (y0 + 1).min(self.th - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let at = |xx: usize, yy: usize| self.alpha[yy * self.tw + xx];
        let top = at(x0, y0) * (1.0 - fx) + at(x1, y0) * fx;
        let bottom = at(x0, y1) * (1.0 - fx) + at(x1, y1) * fx;
        top * (1.0 - fy) + bottom * fy
    }

    /// Anti-aliased letter edges can leave light and dark fringes in flat
    /// areas after video compression. Find independent samples beyond the
    /// ink and its one-pixel edge, once per template. These samples are
    /// never themselves adjusted, so the pass is order-independent.
    fn edge_samples(&self, stride: usize) -> Vec<Edge> {
        let (w, h) = (self.tw, self.th);
        let mut adjacent = vec![0_f32; w * h];
        for y in 1..h - 1 {
            for x in 1..w - 1 {
                let i = y * w + x;
                adjacent[i] = [i, i - 1, i + 1, i - w, i + w]
                    .into_iter()
                    .map(|j| self.alpha[j])
                    .fold(0., f32::max);
            }
        }
        let mut out = vec![];
        let reach = (h / 5).clamp(6, 24);
        for (p, &v) in adjacent.iter().enumerate() {
            if v < 0.09 {
                continue;
            }
            let (x, y) = (p % w, p / w);
            let mut edge = Edge {
                pixel: (y * stride + x) as u32,
                free: [0; 8],
                count: 0,
            };
            for (dx, dy) in [
                (-1, -1),
                (-1, 0),
                (-1, 1),
                (0, -1),
                (0, 1),
                (1, -1),
                (1, 0),
                (1, 1),
            ] {
                for r in 2..=reach as isize {
                    let (a, b) = (x as isize + dx * r, y as isize + dy * r);
                    if a < 1 || b < 1 || a >= w as isize - 1 || b >= h as isize - 1 {
                        break;
                    }
                    let (a, b) = (a as usize, b as usize);
                    if adjacent[b * w + a] == 0. {
                        edge.free[edge.count as usize] = (b * stride + a) as u32;
                        edge.count += 1;
                        break;
                    }
                }
            }
            if edge.count >= 5 {
                out.push(edge);
            }
        }
        out
    }

    fn limit_fringes(&self, f: &mut Frame, (x, y): (f32, f32)) {
        if self.edges.is_empty() || x < 0. || y < 0. {
            return;
        }
        let (x, y) = (x.round() as usize, y.round() as usize);
        if x + self.tw > f.w || y + self.th > f.h {
            return;
        }
        let origin = y * f.w + x;
        for edge in &self.edges {
            let mut values = [0u8; 8];
            let len = edge.count as usize;
            for (v, &index) in values[..len].iter_mut().zip(&edge.free) {
                *v = f.y[origin + index as usize];
            }
            values[..len].sort_unstable();
            // Do not smooth competing colours or impose a flat patch on
            // textured detail. Only limit outliers when the samples agree.
            let trim = len / 6;
            let (lo, hi) = (values[trim], values[len - 1 - trim]);
            if hi - lo <= 12 {
                let v = &mut f.y[origin + edge.pixel as usize];
                *v = (*v).clamp(lo, hi);
            }
        }
    }

    /// Undo the mark in `f` with its top-left at sub-pixel offset `o`.
    fn undo(&self, f: &mut Frame, o: (f32, f32)) {
        let (w, h) = (f.w, f.h);
        let [cy, cu, cv] = self.colour;
        let x0 = (o.0.floor() as isize - 1).max(0);
        let y0 = (o.1.floor() as isize - 1).max(0);
        let x1 = ((o.0 + self.tw as f32).ceil() as isize + 1).min(w as isize);
        let y1 = ((o.1 + self.th as f32).ceil() as isize + 1).min(h as isize);
        for y in y0..y1 {
            for x in x0..x1 {
                let a = self.alpha_at(x as f32 - o.0, y as f32 - o.1).min(MAX_ALPHA);
                if a <= 0.0 {
                    continue;
                }
                let i = y as usize * w + x as usize;
                f.y[i] = ((f32::from(f.y[i]) - a * cy) / (1.0 - a))
                    .round()
                    .clamp(0.0, 255.0) as u8;
            }
        }
        self.limit_fringes(f, o);
        // Chroma at half size: each pair's opacity is its 2×2 luma pixels' average, sampled at
        // the same sub-pixel place rather than snapped to the nearest whole pixel.
        let cx0 = (x0 & !1).max(0);
        let cy0 = (y0 & !1).max(0);
        let mut y = cy0;
        while y < y1 {
            let mut x = cx0;
            while x < x1 {
                if x + 1 < w as isize && y + 1 < h as isize {
                    let a = (self.alpha_at(x as f32 - o.0, y as f32 - o.1)
                        + self.alpha_at(x as f32 + 1.0 - o.0, y as f32 - o.1)
                        + self.alpha_at(x as f32 - o.0, y as f32 + 1.0 - o.1)
                        + self.alpha_at(x as f32 + 1.0 - o.0, y as f32 + 1.0 - o.1))
                        / 4.0;
                    let a = a.min(MAX_ALPHA);
                    if a > 0.0 {
                        let c = (y as usize / 2) * w + x as usize;
                        f.uv[c] = ((f32::from(f.uv[c]) - a * cu) / (1.0 - a))
                            .round()
                            .clamp(0.0, 255.0) as u8;
                        f.uv[c + 1] = ((f32::from(f.uv[c + 1]) - a * cv) / (1.0 - a))
                            .round()
                            .clamp(0.0, 255.0) as u8;
                    }
                }
                x += 2;
            }
            y += 2;
        }
    }

    /// What was learned, for logs: size, colour, opacity at its most opaque, whether undone.
    pub fn describe(&self) -> String {
        let mut a = self.alpha.clone();
        a.sort_by(f32::total_cmp);
        let on = a.iter().filter(|&&v| v > 0.0).count();
        format!(
            "{}x{} mark, colour Y{:.0} Cb{:.0} Cr{:.0}, opacity p90 {:.2} p99 {:.2} over {} px, match {:.2}, {}",
            self.tw,
            self.th,
            self.colour[0],
            self.colour[1],
            self.colour[2],
            a[a.len() * 9 / 10],
            a[a.len() * 99 / 100],
            on,
            self.typical_match,
            if self.confident { "undone" } else { "filled" }
        )
    }

    /// Take the mark out of `f`, looked for around its hand box `bbox`. False (and `f` left as
    /// it is) when the mark isn't clearly there.
    pub fn apply(&self, f: &mut Frame, bbox: Rect) -> bool {
        self.apply_near(f, bbox, search_base(self.tw, self.th))
    }

    pub(crate) fn apply_strokes(&self, f: &mut Frame, bbox: Rect) -> bool {
        self.apply_near(f, bbox, (self.th / 11).clamp(6, 14))
    }

    fn apply_near(&self, f: &mut Frame, bbox: Rect, base: usize) -> bool {
        let search = slack(bbox, self.tw, self.th) + base;
        let at = centred(bbox, self.tw, self.th);
        let Some((o, sc)) = (if self.subpixel {
            self.locate_precise(f, at, search)
        } else {
            self.locate_parts(f, at, search)
                .map(|(o, sc, _, _, _)| ((o.0 as f32, o.1 as f32), sc))
        }) else {
            return false;
        };
        if sc < PRESENT * self.typical_match {
            return false;
        }
        self.undo(f, o);
        true
    }
}

/// Luma at fractional coordinate `(x, y)`, edges clamped.
fn sample_bilinear(px: &[u8], w: usize, h: usize, x: f32, y: f32) -> f32 {
    if w == 0 || h == 0 {
        return 0.0;
    }
    let x = x.clamp(0.0, (w - 1) as f32);
    let y = y.clamp(0.0, (h - 1) as f32);
    let (x0, y0) = (x.floor() as usize, y.floor() as usize);
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    let (fx, fy) = (x - x0 as f32, y - y0 as f32);
    let at = |xx: usize, yy: usize| f32::from(px[yy * w + xx]);
    let top = at(x0, y0) * (1.0 - fx) + at(x1, y0) * fx;
    let bottom = at(x0, y1) * (1.0 - fx) + at(x1, y1) * fx;
    top * (1.0 - fy) + bottom * fy
}

/// The average of `values` over the `keep` pixels within `r` of each pixel (`or` where none are).
fn local_avg(values: &[f32], keep: &[bool], w: usize, h: usize, r: usize, or: f32) -> Vec<f32> {
    let mut sum = vec![0f64; (w + 1) * (h + 1)];
    let mut cnt = vec![0u32; (w + 1) * (h + 1)];
    for y in 0..h {
        let (mut rs, mut rc) = (0f64, 0u32);
        for x in 0..w {
            if keep[y * w + x] {
                rs += f64::from(values[y * w + x]);
                rc += 1;
            }
            let i = (y + 1) * (w + 1) + x + 1;
            sum[i] = sum[i - (w + 1)] + rs;
            cnt[i] = cnt[i - (w + 1)] + rc;
        }
    }
    (0..w * h)
        .map(|j| {
            let (x, y) = (j % w, j / w);
            let (xa, ya, xb, yb) = (
                x.saturating_sub(r),
                y.saturating_sub(r),
                (x + r + 1).min(w),
                (y + r + 1).min(h),
            );
            let at = |xx: usize, yy: usize| yy * (w + 1) + xx;
            let s = sum[at(xb, yb)] + sum[at(xa, ya)] - sum[at(xb, ya)] - sum[at(xa, yb)];
            let c = cnt[at(xb, yb)] + cnt[at(xa, ya)] - cnt[at(xb, ya)] - cnt[at(xa, yb)];
            if c == 0 {
                or
            } else {
                (s / f64::from(c)) as f32
            }
        })
        .collect()
}

/// How far past its box's slack a mark is looked for: the template is the tightest boxes', a
/// little larger than the mark, so the slack alone falls short of a box's edge.
fn search_base(tw: usize, th: usize) -> usize {
    ((tw.min(th) as f32 * 0.25).round() as usize).clamp(6, 40)
}

/// Top-left of a `tw`×`th` mark centred in box `b`.
fn centred(b: Rect, tw: usize, th: usize) -> (isize, isize) {
    (
        (b.0 + b.2) as isize / 2 - tw as isize / 2,
        (b.1 + b.3) as isize / 2 - th as isize / 2,
    )
}

/// How far a `tw`×`th` mark may sit off the centre of box `b`.
fn slack(b: Rect, tw: usize, th: usize) -> usize {
    ((b.2 - b.0).saturating_sub(tw) / 2).max((b.3 - b.1).saturating_sub(th) / 2)
}

fn detail_gray(g: &Gray) -> Vec<f32> {
    let (w, h) = (g.w, g.h);
    let r = DETAIL_R;
    // Box blur through an integral image.
    let mut integral = vec![0u32; (w + 1) * (h + 1)];
    for y in 0..h {
        let mut row = 0u32;
        for x in 0..w {
            row += u32::from(g.px[y * w + x]);
            integral[(y + 1) * (w + 1) + x + 1] = integral[y * (w + 1) + x + 1] + row;
        }
    }
    let mut out = vec![0f32; w * h];
    for y in 0..h {
        let (ya, yb) = (y.saturating_sub(r), (y + r + 1).min(h));
        for x in 0..w {
            let (xa, xb) = (x.saturating_sub(r), (x + r + 1).min(w));
            let s = integral[yb * (w + 1) + xb] + integral[ya * (w + 1) + xa]
                - integral[ya * (w + 1) + xb]
                - integral[yb * (w + 1) + xa];
            let n = ((yb - ya) * (xb - xa)) as f32;
            out[y * w + x] = f32::from(g.px[y * w + x]) - s as f32 / n;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Time;

    /// #80: reverse-alpha undo samples the learned opacity at the mark's fractional place, rather
    /// than snapping it to the nearest pixel and leaving a one-pixel rim.
    #[test]
    fn subpixel_undo_uses_the_opacity_at_the_fractional_place() {
        let (tw, th) = (8, 4);
        let mut alpha = vec![0.0; tw * th];
        for y in 0..th {
            for x in 0..tw {
                alpha[y * tw + x] = x as f32 / (tw - 1) as f32 * 0.4;
            }
        }
        let mark = TrackedMark {
            tw,
            th,
            alpha,
            colour: [220.0, 128.0, 128.0],
            detail: vec![],
            typical_match: 1.0,
            confident: true,
            subpixel: true,
            edges: vec![],
        };
        let (w, h) = (24, 16);
        let mut f = Frame {
            pts: Time {
                value: 0,
                scale: 1000,
            },
            w,
            h,
            y: vec![100; w * h],
            uv: vec![128; w * h / 2],
        };
        let off = (10.5, 6.25);
        let want = f.clone();
        for y in 0..h {
            for x in 0..w {
                let a = mark.alpha_at(x as f32 - off.0, y as f32 - off.1);
                f.y[y * w + x] = (100.0 * (1.0 - a) + 220.0 * a).round() as u8;
            }
        }
        mark.undo(&mut f, off);
        let max_err =
            f.y.iter()
                .zip(&want.y)
                .map(|(&a, &b)| a.abs_diff(b))
                .max()
                .unwrap_or(0);
        assert!(
            max_err <= 1,
            "sub-pixel undo left luma residual up to {max_err}"
        );
    }
}
