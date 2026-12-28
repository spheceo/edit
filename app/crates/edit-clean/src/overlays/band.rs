//! Coloured captions can bounce, scale or slide between sampled frames.
//! Trace the current ink in its search band. Sweep each connected run from
//! both ends in four directions, preferring the shortest pair whose colours
//! agree. Work in NV12 blocks and write only covered blocks.

use crate::{mask::Rect, Frame};

#[derive(Clone, Copy, Default)]
struct Pixel {
    y: f32,
    u: f32,
    v: f32,
    weight: f32,
}
impl Pixel {
    fn add(&mut self, p: Self, k: f32) {
        self.y += k * p.y;
        self.u += k * p.u;
        self.v += k * p.v;
        self.weight += k;
    }
    fn finish(self) -> Self {
        let r = 1. / self.weight.max(1e-12);
        Self {
            y: self.y * r,
            u: self.u * r,
            v: self.v * r,
            weight: 1.,
        }
    }
}

#[derive(Default, Clone)]
pub(super) struct Band {
    mask: Vec<bool>,
    matches: Vec<usize>,
    pixels: Vec<Pixel>,
    next: Vec<Pixel>,
}

impl Band {
    pub fn repair(
        &mut self,
        f: &mut Frame,
        area: Rect,
        ink: [u8; 3],
        matched: Option<Rect>,
    ) -> bool {
        let (w, h) = (f.w / 2, f.h / 2);
        let (l, t, r, b) = (
            area.0 / 2,
            area.1 / 2,
            (area.2 / 2).min(w),
            (area.3 / 2).min(h),
        );
        if l + 3 >= r || t + 3 >= b {
            return false;
        }
        let (cw, ch) = (r - l, b - t);
        self.mask.resize(cw * ch, false);
        self.mask.fill(false);
        self.matches.clear();
        // Heavy outlines on top captions extend as far above the letters
        // as below. Sampling the border would spread black through the fill.
        let shadow = (h / 70).max(4);
        let before = if area.1 < f.h / 4 {
            shadow
        } else {
            (h / 140).max(2)
        };
        // A distant jacket, car or light may have exactly the subtitle's
        // colour. Keep only matches close to actual outlined strokes.
        let cell = (h / 52).max(4);
        let mut marks = vec![0usize; ch.div_ceil(cell) + 2];
        let margin = (f.h / 230).max(2) * 5;
        let (a, bias) = (i32::from(ink[1]) - 128, i32::from(ink[2]) - 128);
        let power = a * a + bias * bias;
        let mut solid = 0;
        for y in 1..ch - 1 {
            for x in 1..cw - 1 {
                let i = (t + y) * w + l + x;
                let u = f.uv[2 * i];
                let v = f.uv[2 * i + 1];
                let p = (t + y) * 2 * f.w + (l + x) * 2;
                if u.abs_diff(ink[1]).max(v.abs_diff(ink[2])) > 25
                    || (f.y[p].abs_diff(ink[0]) > 39 && f.y[p + f.w + 1].abs_diff(ink[0]) > 39)
                {
                    // A line may zoom in. Its ends are motion blurred for
                    // a few frames and lose saturation while retaining hue.
                    let (u, v) = (i32::from(u) - 128, i32::from(v) - 128);
                    let projection = a * u + bias * v;
                    if power > 2200
                        && projection * 4 > power
                        && projection * 5 <= power * 6
                        && (a * v - bias * u).abs() * 5 < projection
                        && f.y[p] > ink[0] / 3
                    {
                        self.matches.push(y * cw + x);
                    }
                    continue;
                }
                solid += 1;
                self.matches.push(y * cw + x);
                let ax = (l + x) * 2;
                if ax >= margin
                    && ax + margin < f.w
                    && super::glyph::contrast(f, ax, (t + y) * 2, 2)
                {
                    marks[y / cell + 1] += 1;
                }
            }
        }
        let hits = marks.iter().sum::<usize>();
        // Zooming letters can be faint at both ends, but their ink still
        // stays near the baseline. Only tighten the mask if that colour
        // also extends well above or below the row.
        let edge = ch / 6 * cw;
        let outside = self.matches.partition_point(|&i| i < edge) + self.matches.len()
            - self.matches.partition_point(|&i| i < (ch * cw - edge));
        if outside * 10 > self.matches.len() && (hits * 4 < solid || hits * 5 < self.matches.len())
        {
            if matched.is_none() && hits * 12 < solid {
                return false;
            }
            let (x0, y0, x1, y1) = matched.unwrap_or(area);
            let pad = f.h / 26;
            let sharp = |i: usize| {
                let (x, y) = (l + i % cw, t + i / cw);
                let k = 2 * (y * w + x);
                2 * x + pad >= x0
                    && 2 * x <= x1 + pad
                    && 2 * y + pad >= y0
                    && 2 * y <= y1 + pad
                    && f.uv[k].abs_diff(ink[1]).max(f.uv[k + 1].abs_diff(ink[2])) < 12
                    && f.y[2 * (y * f.w + x)].abs_diff(ink[0]) < 15
            };
            // On the first frames of a zoom, motion-blurred ends can
            // lose the solid colour. Accept those only on the strongest
            // rows of outlined ink.
            let blurred = matched.is_none()
                && self.matches.iter().filter(|&&i| sharp(i)).count() * 4 < hits * 5;
            let peak = marks.iter().copied().max().unwrap_or_default();
            self.matches
                .retain(|&i| sharp(i) || (blurred && marks[i / cw / cell + 1] * 12 >= peak));
            solid = solid.min(self.matches.len());
        }
        let (mut left, mut right, mut top, mut bottom) = (cw, 0, ch, 0);
        let mut size = 0;
        for &i in &self.matches {
            let (x, y) = (i % cw, i / cw);
            let row = y / cell;
            if marks[row] + marks[row + 1] + marks[row + 2] < 3 {
                continue;
            }
            size += 1;
            left = left.min(x);
            right = right.max(x);
            top = top.min(y);
            bottom = bottom.max(y);
            let start = x.saturating_sub(before).max(1);
            let end = (x + shadow + 1).min(cw - 1);
            for yy in y.saturating_sub(before).max(1)..(y + shadow + 1).min(ch - 1) {
                self.mask[yy * cw + start..yy * cw + end].fill(true);
            }
        }
        if size.min(solid) < (w * h / 5200).max(24)
            || right.saturating_sub(left) < w / 36
            || 12 * hits < solid
        {
            return false;
        }
        self.pixels.resize(cw * ch, Pixel::default());
        self.next.resize(cw * ch, Pixel::default());
        for (i, px) in self.pixels.iter_mut().enumerate() {
            if self.mask[i] {
                *px = Pixel::default();
                continue;
            }
            let x = l + i % cw;
            let y = t + i / cw;
            let k = 2 * (y * w + x);
            let p = 2 * (y * f.w + x);
            let a = u16::from(f.y[p])
                + u16::from(f.y[p + 1])
                + u16::from(f.y[p + f.w])
                + u16::from(f.y[p + f.w + 1]);
            *px = Pixel {
                y: f32::from(a) * 0.25,
                u: f32::from(f.uv[k]),
                v: f32::from(f.uv[k + 1]),
                weight: 1.,
            };
        }
        for i in cw..cw * (ch - 1) {
            if !self.mask[i] {
                continue;
            }
            for d in [1, cw, cw - 1, cw + 1] {
                if self.mask[i - d] {
                    continue;
                }
                let mut j = i + d;
                while self.mask[j] {
                    j += d;
                }
                let (a, b) = (self.pixels[i - d], self.pixels[j]);
                let diff = (a.y - b.y).abs() + 0.5 * ((a.u - b.u).abs() + (a.v - b.v).abs());
                let len = ((j - i) / d + 1) as f32;
                let diag = if d == 1 || d == cw { 1. } else { 0.5 };
                let weight = diag / ((len + 3.) * (diff + 4.)).powi(2);
                let mut ratio = 1. / len;
                for k in (i..j).step_by(d) {
                    self.pixels[k].add(a, weight * (1. - ratio));
                    self.pixels[k].add(b, weight * ratio);
                    ratio += 1. / len;
                }
            }
        }
        for (i, p) in self.pixels.iter_mut().enumerate() {
            if self.mask[i] {
                *p = p.finish();
            }
        }
        self.next.copy_from_slice(&self.pixels);
        for _ in 0..3 {
            for (i, on) in self.mask.iter().enumerate() {
                if !on {
                    continue;
                }
                let mut p = Pixel::default();
                for j in [i - 1, i + 1, i - cw, i + cw] {
                    p.add(self.pixels[j], 0.25);
                }
                self.next[i] = p;
            }
            std::mem::swap(&mut self.pixels, &mut self.next);
        }
        for (i, on) in self.mask.iter().enumerate() {
            if !on {
                continue;
            }
            let x = l + i % cw;
            let y = t + i / cw;
            let k = 2 * (y * w + x);
            let p = 2 * (y * f.w + x);
            let q = self.pixels[i];
            f.uv[k] = (q.u + 0.5) as u8;
            f.uv[k + 1] = (q.v + 0.5) as u8;
            for (j, a, b) in [
                (p, i - 1, i - cw),
                (p + 1, i + 1, i - cw),
                (p + f.w, i - 1, i + cw),
                (p + f.w + 1, i + 1, i + cw),
            ] {
                f.y[j] = (0.6 * q.y + 0.2 * (self.pixels[a].y + self.pixels[b].y) + 0.5) as u8;
            }
        }
        let bounds = (
            (l + left.saturating_sub(before)) * 2,
            (t + top.saturating_sub(before)) * 2,
            (l + (right + shadow + 1).min(cw)) * 2,
            (t + (bottom + shadow + 1).min(ch)) * 2,
        );
        super::texture::apply(f, bounds, false, |x, y| {
            self.mask[(y / 2 - t) * cw + x / 2 - l]
        });
        true
    }
}
