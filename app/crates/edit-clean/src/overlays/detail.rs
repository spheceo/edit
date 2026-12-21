//! Some bright lettering that looks solid on dark frames still transmits a
//! moving railing or a striped shirt. In a small neighbourhood the temporal
//! mean shifts with the ink and its standard deviation scales with the
//! transmitted picture. Use the clearer half of the neighbours as a reference.
//! Restore detail only where that fit has support and the current picture
//! actually has structure. Keep the spatial fill on flat or opaque surfaces.

use super::patch::{self, Patch};
use crate::Frame;
use std::sync::Arc;
#[derive(Clone, Copy, Default)]
struct Coeff {
    gain: f32,
    offset: f32,
}
#[derive(Clone)]
pub(super) struct Detail {
    origin: (usize, usize),
    w: usize,
    h: usize,
    coeff: Arc<[Coeff]>,
    signal: Vec<f32>,
}
impl Detail {
    pub fn fit(frames: &[Frame], patch: &Patch) -> Option<Self> {
        let (w, h) = (frames[0].w, frames[0].h);
        let (l, t, r, b) = patch.rect;
        if frames.len() < 20
            || (r - l) * (b - t) > 90_000
            || (r - l) > w / 4
            || (b - t) > h / 4
            || t < h / 3
        {
            return None;
        }
        let d = (h / 48).clamp(8, 32);
        let (x0, y0, x1, y1) = patch::pad(patch.rect, d, (w, h));
        if l < x0 + 4 || t < y0 + 4 || r + 4 > x1 || b + 4 > y1 {
            return None;
        }
        let (cols, rows) = (x1 - x0, y1 - y0);
        let mut moments = Vec::with_capacity(cols * rows);
        for y in y0..y1 {
            for x in x0..x1 {
                let p = y * w + x;
                let (mut sum, mut squared) = (0., 0.);
                for f in frames {
                    let v = f.y[p] as f32;
                    sum += v;
                    squared += v * v;
                }
                let mean = sum / frames.len() as f32;
                moments.push((
                    mean,
                    (squared / frames.len() as f32 - mean * mean).max(0.).sqrt(),
                ));
            }
        }
        // Bound the stencil cost independently of resolution. The coefficients
        // are shared across the workers, with one small luma buffer each.
        let mut coeff = vec![
            Coeff {
                gain: 1.,
                offset: 0.
            };
            cols * rows
        ];
        // Demand a compact set of light, neutral strokes which still vary
        // over time. Solid ink and a stationary background have no inverse.
        let (mut changed, mut bright, mut varied, mut neutral) = (0usize, 0usize, 0usize, 0usize);
        let mut near = Vec::new();
        let hop = (d / 5).max(1);
        for y in t..b {
            for x in l..r {
                let i = (y - y0) * cols + x - x0;
                let (level, spread) = moments[i];
                near.clear();
                for yy in ((y - y0).saturating_sub(d)..=(y - y0 + d).min(rows - 1)).step_by(hop) {
                    for xx in ((x - x0).saturating_sub(d)..=(x - x0 + d).min(cols - 1)).step_by(hop)
                    {
                        near.push(moments[yy * cols + xx]);
                    }
                }
                let half = near.len() / 2;
                near.select_nth_unstable_by(half, |a, b| b.1.total_cmp(&a.1));
                let (mut m, mut s) = (0., 0.);
                for &(v, sigma) in &near[..half] {
                    m += v;
                    s += sigma;
                }
                let shift = m / half as f32 - level;
                let gain = ((s / half as f32 + 1.5) / (spread + 1.5)).clamp(1., 7.);
                let strength = ((shift.abs().max((gain - 1.) * 60.) - 5.) / 11.).clamp(0., 1.);
                coeff[i] = Coeff {
                    gain: 1. + (gain - 1.) * strength,
                    offset: (shift + level * (1. - gain)) * strength,
                };
                if shift.abs() > 30. || gain > 1.9 {
                    changed += 1;
                    bright += usize::from(shift < -30.);
                    varied += usize::from(spread > 3.);
                    let c = y / 2 * w + (x & !1);
                    let tint = frames
                        .iter()
                        .map(|f| usize::from(f.uv[c].abs_diff(128).max(f.uv[c + 1].abs_diff(128))))
                        .sum::<usize>();
                    neutral += usize::from(tint < frames.len() * 12);
                }
            }
        }
        let area = (r - l) * (b - t);
        if changed * 15 < area
            || changed * 5 > area * 3
            || bright * 4 < changed * 3
            || varied * 5 < changed * 3
            || neutral * 5 < changed * 4
        {
            return None;
        }
        Some(Self {
            origin: (x0, y0),
            w: cols,
            h: rows,
            coeff: coeff.into(),
            signal: Vec::new(),
        })
    }
    // Sample before the brush fills missing colours. Keep its chroma,
    // since subsampling mixes ink and background at letter boundaries.
    pub fn prepare(&mut self, f: &Frame) {
        let (x0, y0) = self.origin;
        self.signal.resize(self.w * self.h, 0.);
        for (y, row) in self.signal.chunks_exact_mut(self.w).enumerate() {
            let start = (y + y0) * f.w + x0;
            for (x, v) in row.iter_mut().enumerate() {
                let c = self.coeff[y * self.w + x];
                *v = (f.y[start + x] as f32 * c.gain + c.offset).clamp(0., 255.);
            }
        }
    }
    pub fn apply(&self, f: &mut Frame, patch: &Patch) {
        let (x0, y0) = self.origin;
        let (l, t, r, b) = patch.rect;
        for y in t..b {
            for x in l..r {
                if !patch.covers(x, y) {
                    continue;
                }
                let i = (y - y0) * self.w + x - x0;
                let g = self.coeff[i].gain;
                let mut sum = 0.;
                let mut sq = 0.;
                let mut total = 0.;
                for dy in 0..7 {
                    let j = i + (dy * self.w) - 3 * self.w - 3;
                    for k in j..j + 7 {
                        let value = self.signal[k];
                        let weight = 1. / (1. + (self.coeff[k].gain - 1.).min(5.) * 1.25);
                        sum += weight * value;
                        sq += weight * value * value;
                        total += weight;
                    }
                }
                // Near-flat areas need the spatial estimate. The stronger
                // the inverse, the more quantization noise it can expose.
                let mean = sum / total;
                let variance = (sq / total - mean * mean).max(0.);
                let noise = (g * 4.5).powi(2) + 25.;
                let v = self.signal[i];
                let denoise = (noise / (variance + 10.)).clamp(0., 1.);
                let restored = v + (mean - v) * denoise;
                let dst = &mut f.y[y * f.w + x];
                let confidence = (variance / (variance + 50.)).clamp(0., 1.);
                *dst = (f32::from(*dst) + (restored - f32::from(*dst)) * confidence + 0.5) as u8;
            }
        }
    }
}
