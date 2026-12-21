//! Learn a translucent picture over moving footage in its native YUV planes.
//! For two nearby pixels the camera often sees the same surface. Robustly fit
//! the difference against the mean over time. Moving edges and text are
//! outliers. Integrate these local measurements from a clear border, first on
//! a coarse grid for wide strokes, then at pixel spacing for antialiasing.
//!
//! The inverse is an affine transform per pixel, so a door or fabric can
//! still move behind a logo. A second, screened gradient pass attenuates seams
//! where that assumption breaks (gammas, clipped ink and chroma subsampling).
//! Strong picture edges survive. Both fits and the stencil are shared by
//! every frame. Each rendering worker only needs its own scratch planes.

use crate::{mask::Rect, Frame};
use std::sync::Arc;

#[derive(Debug, Default, Copy, Clone)]
struct Field {
    gain: f32,
    offset: f32,
}

fn edge(a: &[u8], b: &[u8], base: f32, dist: usize) -> Field {
    let mut d = 0.;
    let mut k = 0.;
    // Iteratively reweighted least squares with a progressively tighter residual.
    for t in 0..4 {
        let mut w = 0.;
        let mut xx = 0.;
        let mut xy = 0.;
        let mut x = 0.;
        let mut y = 0.;
        let cutoff = match t {
            0 => 140.,
            1 => 20.,
            2 => 6.,
            _ => 2.5,
        } * (dist as f32).sqrt();
        for (&ai, &bi) in a.iter().zip(b) {
            let (a, b) = (ai as f32, bi as f32);
            let v = a - b;
            let u = (a + b) * 0.5 - base;
            let res = v - (k * u + d);
            let wt = 1. / (1. + (res / cutoff).powi(2));
            w += wt;
            x += wt * u;
            y += wt * v;
            xx += wt * u * u;
            xy += wt * u * v;
        }
        w = w.max(0.001);
        k = ((xy - x * y / w) / (xx - x * x / w + 30. * w)).clamp(-0.95, 0.95);
        d = (y - k * x) / w;
    }
    // log((1-k/2)/(1+k/2)), through its cubic term.
    Field {
        gain: -k * (1. + k * k / 12.),
        offset: -d,
    }
}
fn solve(
    values: &[u8],
    w: usize,
    h: usize,
    n: usize,
    base: f32,
    guide: Option<&[f32]>,
) -> Vec<Field> {
    let mut field = vec![Field::default(); w * h];
    if let Some(g) = guide {
        for (i, v) in g.iter().enumerate() {
            field[i].gain = *v;
        }
    }
    let mut horiz = vec![Field::default(); w * h];
    let mut vert = vec![Field::default(); w * h];
    for s in SCALES {
        if 2 * s >= w.min(h) {
            continue;
        }
        let i2 = (h - 1) / s * s;
        let j2 = (w - 1) / s * s;
        for y in (0..=i2).step_by(s) {
            for x in (0..=j2).step_by(s) {
                let i = y * w + x;
                let pair = |j| {
                    edge(
                        &values[i * n..(i + 1) * n],
                        &values[j * n..(j + 1) * n],
                        base,
                        s,
                    )
                };
                if x >= s {
                    horiz[i] = pair(i - s);
                }
                if y >= s {
                    vert[i] = pair(i - s * w);
                }
                if s < 16 && (x % (2 * s) != 0 || y % (2 * s) != 0) {
                    let j = (y / (2 * s) * 2 * s) * w + x / (2 * s) * 2 * s;
                    let dx = x % (2 * s) * 2;
                    let dy = y % (2 * s) * 2 * w;
                    if j + dx + dy < w * h && j % w + dx < w && y > 0 && x > 0 && y < i2 && x < j2 {
                        let mut p = Field::default();
                        for o in [j, j + dx, j + dy, j + dx + dy] {
                            p.gain += field[o].gain * 0.25;
                            p.offset += field[o].offset * 0.25;
                        }
                        if guide.is_none() {
                            field[i].gain = p.gain;
                        }
                        field[i].offset = p.offset;
                    }
                }
            }
        }
        for it in 0..(if s == 16 { 50 } else { 10 }) {
            for y in (s..i2).step_by(s) {
                for x in (s..j2).step_by(s) {
                    let i = y * w + x;
                    let mut gs = 0.;
                    let mut ps = 0.;
                    for (j, dir, f) in [
                        (i - s, 1., horiz[i]),
                        (i + s, -1., horiz[i + s]),
                        (i - w * s, 1., vert[i]),
                        (i + w * s, -1., vert[i + s * w]),
                    ] {
                        gs += field[j].gain + dir * f.gain;
                        let g = (field[j].gain + field[i].gain) * 0.5;
                        ps += field[j].offset + dir * f.offset * (1. + g + 0.5 * g * g);
                    }
                    let p = &mut field[i];
                    let rate = if it < 3 { 1. } else { 1.42 };
                    if guide.is_none() {
                        p.gain = (p.gain + rate * (0.25 * gs - p.gain)).clamp(-0.05, 0.97);
                    }
                    p.offset += rate * (0.25 * ps - p.offset);
                }
            }
        }
    }
    field
}

const SCALES: [usize; 5] = [16, 8, 4, 2, 1];
#[derive(Clone)]
pub(super) struct Layer {
    rect: Rect,
    grids: [Grid; 3],
}

impl Layer {
    pub fn new(frames: &[Frame], r: Rect) -> Self {
        let f = &frames[0];
        let (fw, fh) = (f.w, f.h);
        let n = frames.len();
        let pad = (fh / 27).max(6);
        let (x0, y0, x1, y1) = (
            r.0.saturating_sub(pad) & !1,
            r.1.saturating_sub(pad) & !1,
            (r.2 + pad).min(fw) & !1,
            (r.3 + pad).min(fh) & !1,
        );
        let (w, h) = (x1 - x0, y1 - y0);
        let channel = |c: usize, g: Option<&[f32]>| {
            let step = if c == 0 { 1 } else { 2 };
            let (cw, ch) = (w / step, h / step);
            let mut v = vec![0; n * cw * ch];
            for (t, f) in frames.iter().enumerate() {
                let (plane, x, y) = if c == 0 {
                    (&f.y, x0, y0)
                } else {
                    (&f.uv, x0 + c - 1, y0 / 2)
                };
                for row in 0..ch {
                    for col in 0..cw {
                        v[(row * cw + col) * n + t] = plane[(y + row) * fw + x + col * step];
                    }
                }
            }
            solve(&v, cw, ch, n, if c == 0 { 100. } else { 128. }, g)
        };
        let y = channel(0, None);
        let gain = (0..w * h / 4)
            .map(|i| {
                let p = (i / (w / 2)) * 2 * w + i % (w / 2) * 2;
                [p, p + 1, p + w, p + w + 1]
                    .iter()
                    .map(|i| y[*i].gain)
                    .sum::<f32>()
                    * 0.25
            })
            .collect::<Vec<_>>();
        let grids = [
            Grid::new(w, h, y, false, 16),
            Grid::new(w / 2, h / 2, channel(1, Some(&gain)), true, 8),
            Grid::new(w / 2, h / 2, channel(2, Some(&gain)), true, 8),
        ];
        Self {
            grids,
            rect: (x0, y0, x1, y1),
        }
    }
    /// In a dark shot with little motion, the gain and offset of a
    /// translucent mark are poorly conditioned. A recurring, nearly uniform
    /// shadow provides a black level independent of the logo. Estimate the
    /// tint from the same instants in all three planes, then invert it while
    /// retaining each frame's deviations from that level. No temporal average
    /// is substituted for a frame. Refuse bright plates and busy borders.
    pub(super) fn on_shadows(frames: &[Frame], (l, t, r, b): Rect) -> Option<Self> {
        if frames.len() < 20 {
            return None;
        }
        let (fw, fh) = (frames[0].w, frames[0].h);
        let pad = (fh / 27).max(6);
        let (x0, y0) = (l.saturating_sub(pad) & !1, t.saturating_sub(pad) & !1);
        let (w, h) = (((r + pad).min(fw) & !1) - x0, ((b + pad).min(fh) & !1) - y0);
        let mut border: [Vec<u8>; 3] = Default::default();
        for y in (y0..y0 + h).step_by(6) {
            for x in (x0..x0 + w).step_by(6) {
                if (l..r).contains(&x) && (t..b).contains(&y) {
                    continue;
                }
                for f in frames.iter().step_by(4) {
                    let c = y / 2 * fw + x;
                    border[0].push(f.y[y * fw + x]);
                    border[1].push(f.uv[c]);
                    border[2].push(f.uv[c + 1]);
                }
            }
        }
        let n = border[0].len();
        if n < 64 {
            return None;
        }
        let mut zero = [0.; 3];
        for (channel, samples) in border.iter_mut().enumerate() {
            samples.sort_unstable();
            if samples[n * 4 / 5] - samples[n / 5] > 18 {
                return None;
            }
            zero[channel] = f32::from(samples[n / 2]);
        }
        if zero[0] > 65. {
            return None;
        }
        let mut coeff = [
            vec![Field::default(); w * h],
            vec![Field::default(); w * h / 4],
            vec![Field::default(); w * h / 4],
        ];
        let mut order = [(0u8, 0usize); 64];
        let (mut tinted, mut light) = (0, 0);
        for y in (0..h).step_by(2) {
            for x in (0..w).step_by(2) {
                let (px, py) = (x + x0, y + y0);
                let dist = l
                    .saturating_sub(px)
                    .max(px.saturating_sub(r))
                    .max(t.saturating_sub(py))
                    .max(py.saturating_sub(b));
                if dist >= pad {
                    continue;
                }
                let mix = 1. - dist as f32 / pad as f32;
                let pos = py * fw + px;
                let c = py / 2 * fw + px;
                for (k, f) in frames.iter().enumerate() {
                    order[k] = (f.y[pos], k);
                }
                let block = &mut order[..frames.len()];
                block.sort_unstable();
                let count = frames.len() / 6;
                let mut yuv = [0.; 3];
                let mut luma = [0.; 4];
                for &(_, k) in &block[count / 3..count + count / 3] {
                    let f = &frames[k];
                    for (p, delta) in luma.iter_mut().zip([0, 1, fw, fw + 1]) {
                        *p += f32::from(f.y[pos + delta]) / count as f32;
                    }
                    yuv[1] += f32::from(f.uv[c]) / count as f32;
                    yuv[2] += f32::from(f.uv[c + 1]) / count as f32;
                }
                yuv[0] = luma.iter().sum::<f32>() / 4.;
                let tint = (yuv[1] - zero[1]).abs().max((yuv[2] - zero[2]).abs());
                if dist == 0 {
                    tinted += usize::from(tint >= 16.);
                    light += usize::from(yuv[0] > 165.);
                }
                let gain = (1.
                    + mix * (((yuv[0] - zero[0]).max(0.) / 150.).max(tint / 92.)).min(0.72))
                .ln();
                let field = |level: f32, channel: usize| {
                    let base = if channel == 0 { 100. } else { 128. };
                    Field {
                        gain,
                        offset: mix * (zero[channel] - level) + (base - level) * (gain.exp() - 1.),
                    }
                };
                for (i, level) in luma.into_iter().enumerate() {
                    coeff[0][(y + i / 2) * w + x + i % 2] = field(level, 0);
                }
                for channel in 1..=2 {
                    coeff[channel][y / 2 * (w / 2) + x / 2] = field(yuv[channel], channel);
                }
            }
        }
        let area = (r - l) * (b - t) / 4;
        if tinted * 30 < area || light * 50 > area {
            return None;
        }
        let [y, u, v] = coeff;
        let scale = (fh / 128).clamp(2, 16);
        Some(Self {
            rect: (x0, y0, x0 + w, y0 + h),
            // Scale the stencil with image height. On smaller pictures a
            // coarse pass can erase the moving light under the lettering.
            grids: [
                Grid::new(w, h, y, false, scale),
                Grid::new(w / 2, h / 2, u, true, scale.min(8)),
                Grid::new(w / 2, h / 2, v, true, scale.min(8)),
            ],
        })
    }
    pub(super) fn apply(&mut self, f: &mut Frame) {
        let (x0, y0, _, _) = self.rect;
        let stride = f.w;
        let feather = (f.h as f32 / 44.).max(2.);
        for (channel, g) in self.grids.iter_mut().enumerate() {
            let (plane, step, off) = match channel {
                0 => (&mut f.y, 1, y0 * stride + x0),
                c => (&mut f.uv, 2, y0 / 2 * stride + x0 + c - 1),
            };
            for row in 0..g.h {
                let line = off + row * stride;
                for col in 0..g.w {
                    let i = row * g.w + col;
                    let a = g.coeff[i];
                    g.q[i] = plane[line + col * step] as f32 * a.gain + a.offset;
                }
            }
            g.restore();
            if channel == 0 {
                g.suppress_rings((f.h / 130).max(2));
            }
            for row in 0..g.h {
                let line = off + row * stride;
                let dy = row.min(g.h - 1 - row);
                for col in 0..g.w {
                    let p = line + col * step;
                    let i = row * g.w + col;
                    let t = ((dy.min(col).min(g.w - 1 - col) * step) as f32 / feather).min(1.);
                    let original = plane[p] as f32;
                    plane[p] = (original + t * (g.q[i] + g.field[i] - original) + 0.5) as u8;
                }
            }
        }
    }
}

#[derive(Copy, Clone, Default)]
struct Difference {
    x: f32,
    y: f32,
}
#[derive(Clone)]
struct Grid {
    w: usize,
    h: usize,
    chroma: bool,
    coeff: Arc<[Field]>,
    levels: Vec<(usize, Arc<[Difference]>)>,
    field: Vec<f32>,
    q: Vec<f32>,
    grad: Vec<f32>,
    tmp: Vec<f32>,
}
impl Grid {
    fn new(w: usize, h: usize, mut coeff: Vec<Field>, chroma: bool, max_scale: usize) -> Self {
        let mut levels = vec![];
        for s in SCALES {
            if s > max_scale || s * 2 >= h.min(w) {
                continue;
            }
            let cols = w.div_ceil(s);
            let mut dif = vec![Difference::default(); cols * h.div_ceil(s)];
            for y in (0..h).step_by(s) {
                for x in (0..w).step_by(s) {
                    let i = y * w + x;
                    let edge = |j: usize| {
                        let mut e = 0f32;
                        let r = if chroma { 2i32 } else { 1 };
                        for b in -r..=r {
                            for a in -r..=r {
                                let shift = |p: usize| {
                                    let x = (p % w).saturating_add_signed(a as isize).min(w - 1);
                                    let y = (p / w).saturating_add_signed(b as isize).min(h - 1);
                                    y * w + x
                                };
                                let (m, n) = (shift(i), shift(j));
                                let d = (coeff[m].offset - coeff[n].offset).abs()
                                    + 60. * (coeff[m].gain - coeff[n].gain).abs();
                                let signal = if chroma {
                                    coeff[m].offset.abs().max(coeff[n].offset.abs()) * 1.5
                                } else {
                                    ((coeff[m].gain - 0.25) * 22.).clamp(0., 5.)
                                };
                                e = e.max(d.max(signal));
                            }
                        }
                        (e / 2.6 - 0.6).clamp(0., 1.)
                    };
                    let k = y / s * cols + x / s;
                    if x >= s {
                        dif[k].x = edge(i - s);
                    }
                    if y >= s {
                        dif[k].y = edge(i - s * w);
                    }
                }
            }
            levels.push((s, dif.into()))
        }
        let base = if chroma { 128. } else { 100. };
        for a in &mut coeff {
            a.gain = a.gain.max(0.).exp();
            a.offset += base * (1. - a.gain);
        }
        Self {
            w,
            h,
            levels,
            coeff: coeff.into(),
            chroma,
            field: vec![0.; w * h],
            q: vec![0.; w * h],
            grad: vec![0.; w * h],
            tmp: vec![0.; w * h],
        }
    }
    fn restore(&mut self) {
        let (w, h) = (self.w, self.h);
        let mut field = &mut self.field;
        let mut tmp = &mut self.tmp;
        tmp.fill(0.);
        let q = &self.q;
        field.fill(0.);
        for (level, (s, dif)) in self.levels.iter().enumerate() {
            let s = *s;
            let i2 = (h - 1) / s * s;
            let j2 = (w - 1) / s * s;
            let grad = &mut self.grad;
            let cols = w.div_ceil(s);
            for y in (s..i2).step_by(s) {
                for x in (s..j2).step_by(s) {
                    let i = y * w + x;
                    if level != 0 && (x % (2 * s) != 0 || y % (2 * s) != 0) {
                        let o = if x % (2 * s) == 0 { s * w } else { s };
                        field[i] = if x % (2 * s) != 0 && y % (2 * s) != 0 {
                            (field[i - o - s * w]
                                + field[i + o - s * w]
                                + field[i - o + s * w]
                                + field[i + o + s * w])
                                * 0.25
                        } else {
                            (field[i - o] + field[i + o]) * 0.5
                        };
                    }
                    let v = q[i];
                    let d = s * w;
                    let limit = if self.chroma {
                        36.
                    } else {
                        32. + 4. * (s as f32).sqrt()
                    };
                    let u = |z: f32| z * (1. - ((z.abs() - limit) / (limit * 2.)).clamp(0., 1.));
                    let k = y / s * cols + x / s;
                    grad[i] = dif[k].x * u(q[i - s] - v)
                        + dif[k + 1].x * u(q[i + s] - v)
                        + dif[k].y * u(q[i - d] - v)
                        + dif[k + cols].y * u(q[i + d] - v);
                }
            }
            let d = s * w;
            // An even iteration count leaves the result in field.
            for _ in 0..if s >= 8 {
                20
            } else if s >= 2 {
                10
            } else {
                6
            } {
                for y in (s..i2).step_by(s) {
                    for x in (s..j2).step_by(s) {
                        let i = y * w + x;
                        tmp[i] = (field[i - s]
                            + field[i + s]
                            + field[i - d]
                            + field[i + d]
                            + grad[i]
                            + field[i])
                            * 0.2;
                    }
                }
                std::mem::swap(&mut field, &mut tmp);
            }
        }
    }

    // On black surfaces a white mark can quantize many levels of shadow to
    // one video code. High gain then amplifies rounding errors into a dark
    // outline. Pull just these pixels towards the local mean, backing off
    // when there is real contrast. Sliding moments use one row of storage.
    fn suppress_rings(&mut self, radius: usize) {
        let (w, h) = (self.w, self.h);
        let mut columns = vec![[0f32; 3]; w];
        let accumulate = |columns: &mut [[f32; 3]], y: usize, sign: f32| {
            for (x, col) in columns.iter_mut().enumerate() {
                let i = y * w + x;
                let v = self.q[i] + self.field[i];
                col[0] += sign * v;
                col[1] += sign * v * v;
                col[2] += sign * (self.coeff[i].gain - 1.27).clamp(0., 0.5);
            }
        };
        for y in 0..radius.min(h) {
            accumulate(&mut columns, y, 1.);
        }
        for y in 0..h {
            if y + radius < h {
                accumulate(&mut columns, y + radius, 1.);
            }
            if y > radius {
                accumulate(&mut columns, y - radius - 1, -1.);
            }
            let rows = (y + radius + 1).min(h) - y.saturating_sub(radius);
            let mut sums = [0.; 3];
            for right in 0..w + radius {
                let x = right.saturating_sub(radius);
                for (k, sum) in sums.iter_mut().enumerate() {
                    if right < w {
                        *sum += columns[right][k];
                    }
                    if x > radius {
                        *sum -= columns[x - radius - 1][k];
                    }
                }
                if right < radius {
                    continue;
                }
                let i = y * w + x;
                self.tmp[i] = self.field[i];
                let v = self.q[i] + self.field[i];
                if v < 82. && sums[2] > 0. {
                    let n = (rows * ((right + 1).min(w) - x.saturating_sub(radius))) as f32;
                    let mean = sums[0] / n;
                    let variance = (sums[1] / n - mean * mean).max(0.);
                    let risk = (sums[2] * 24. / n).min(1.) * ((82. - v) / 38.).min(1.);
                    self.tmp[i] += risk * 64. / (64. + variance) * (mean - v);
                }
            }
        }
        std::mem::swap(&mut self.field, &mut self.tmp);
    }
}
