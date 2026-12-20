//! Precompute the opposite sides of each opaque stroke. On each frame prefer
//! short paths whose endpoints agree in luma and chroma. This continues a
//! diagonal edge across a letter without smearing a whole rectangle or pulling
//! an unrelated object across a cut. Only the small, even NV12 crop is needed.

use crate::Detection;
use std::sync::Arc;

#[derive(Clone, Copy, Default)]
struct Colour(f32, f32, f32);

impl Colour {
    fn add(&mut self, c: Self, weight: f32) {
        self.0 += c.0 * weight;
        self.1 += c.1 * weight;
        self.2 += c.2 * weight;
    }

    fn scale(self, k: f32) -> Self {
        Self(self.0 * k, self.1 * k, self.2 * k)
    }

    fn difference(self, b: Self) -> f32 {
        (self.0 - b.0).abs() + 0.5 * ((self.1 - b.1).abs() + (self.2 - b.2).abs())
    }
}

struct Pair {
    a: usize,
    b: usize,
    fraction: f32,
    weight: f32,
}

/// Geometry is fixed for an excerpt. A compact list for each covered NV12
/// block avoids rescanning the image, re-growing masks or fitting per frame.
#[derive(Clone)]
pub struct Brush {
    crop: (usize, usize, usize, usize),
    lines: Arc<[(usize, Vec<Pair>)]>,
    covered: Arc<[bool]>,
    colours: Vec<Colour>,
    scratch: Vec<Colour>,
}

impl Brush {
    pub fn new(d: &Detection) -> Option<Self> {
        let (l, _, r, _) = d.bbox;
        if r.saturating_sub(l) > d.frame.0 / 3 {
            return None;
        }
        Self::masked(d.frame, d.bbox, &d.pixels)
    }

    // Subtitles can span the picture. Only the covered blocks need rays.
    pub(crate) fn masked(
        (fw, fh): (usize, usize),
        (l, t, r, b): crate::mask::Rect,
        pixels: &[usize],
    ) -> Option<Self> {
        if fw > 8192
            || fh > 8192
            || !fw.is_multiple_of(2)
            || !fh.is_multiple_of(2)
            || l < 2
            || t < 2
            || l >= r
            || t >= b
            || r > fw.saturating_sub(2)
            || b > fh.saturating_sub(2)
            || pixels.is_empty()
            || b - t > fh / 3
        {
            return None;
        }
        let (x0, y0) = ((l & !1) - 2, (t & !1) - 2);
        let (w, h) = ((r - x0).div_ceil(2) + 1, (b - y0).div_ceil(2) + 1);
        let mut covered = vec![false; w * h];
        for &k in pixels {
            let (x, y) = (k % fw, k / fw);
            if !(l..r).contains(&x) || !(t..b).contains(&y) {
                return None;
            }
            covered[(y - y0) / 2 * w + (x - x0) / 2] = true;
        }
        let mut lines = Vec::new();
        for (i, &on) in covered.iter().enumerate() {
            if !on {
                continue;
            }
            let ray = |sx: i32, sy: i32| {
                let m = sx.abs().max(sy.abs());
                let mut x = (i % w) as i32 * m + m / 2;
                let mut y = (i / w) as i32 * m + m / 2;
                for n in 1..=w.max(h) {
                    x += sx;
                    y += sy;
                    // A clean one-block border surrounds the entire mask.
                    let j = (y / m) as usize * w + (x / m) as usize;
                    if !covered[j] {
                        return Some((j, n as f32));
                    }
                }
                None
            };
            let mut pairs = Vec::with_capacity(12);
            for (a, b) in [
                (1, 0),
                (4, 1),
                (2, 1),
                (1, 1),
                (1, 2),
                (1, 4),
                (0, 1),
                (-1, 4),
                (-1, 2),
                (-1, 1),
                (-2, 1),
                (-4, 1),
            ] {
                let (p, dp) = ray(a, b)?;
                let (q, dq) = ray(-a, -b)?;
                let length =
                    (dp + dq) * ((a * a + b * b) as f32).sqrt() / (a.abs().max(b.abs()) as f32);
                pairs.push(Pair {
                    a: p,
                    b: q,
                    fraction: dp / (dp + dq),
                    weight: 1. / (length + 2.).powi(2),
                });
            }
            lines.push((i, pairs));
        }
        Some(Self {
            crop: (x0, y0, 2 * w, 2 * h),
            lines: lines.into(),
            covered: covered.into(),
            colours: vec![Colour::default(); w * h],
            scratch: vec![Colour::default(); w * h],
        })
    }

    /// Left, top, width and height, in the source picture.
    pub fn crop(&self) -> (usize, usize, usize, usize) {
        self.crop
    }

    pub(crate) fn covers(&self, block: usize) -> bool {
        self.covered[block]
    }

    pub fn apply(&mut self, nv12: &mut [u8]) -> Result<(), String> {
        let (_, _, width, height) = self.crop;
        let w = width / 2;
        if nv12.len() != width * height * 3 / 2 {
            return Err("Incomplete watermark crop".into());
        }
        let (y, uv) = nv12.split_at_mut(width * height);
        for (i, c) in self.colours.iter_mut().enumerate() {
            let p = i / w * 2 * width + i % w * 2;
            let l = u16::from(y[p])
                + u16::from(y[p + 1])
                + u16::from(y[p + width])
                + u16::from(y[p + width + 1]);
            *c = Colour(
                f32::from(l) * 0.25,
                f32::from(uv[2 * i]),
                f32::from(uv[2 * i + 1]),
            );
        }
        for (i, pairs) in self.lines.iter() {
            let mut avg = Colour::default();
            let mut sum = 0.;
            for p in pairs {
                let (a, b) = (self.colours[p.a], self.colours[p.b]);
                let weight = p.weight / (3. + a.difference(b)).powi(2);
                avg.add(a, weight * (1. - p.fraction));
                avg.add(b, weight * p.fraction);
                sum += weight;
            }
            self.colours[*i] = avg.scale(1. / sum);
        }
        // Smooth sampling noise within the strokes, with visible edges fixed.
        self.scratch.copy_from_slice(&self.colours);
        for _ in 0..3 {
            for &(i, _) in self.lines.iter() {
                let mut avg = Colour::default();
                for j in [i - 1, i + 1, i - w, i + w] {
                    avg.add(self.colours[j], 0.25);
                }
                self.scratch[i] = avg;
            }
            std::mem::swap(&mut self.scratch, &mut self.colours);
        }
        for &(i, _) in self.lines.iter() {
            let Colour(l, u, v) = self.colours[i];
            uv[2 * i] = (u + 0.5) as u8;
            uv[2 * i + 1] = (v + 0.5) as u8;
            let p = i / w * 2 * width + i % w * 2;
            for (o, dx, dy) in [
                (p, i - 1, i - w),
                (p + 1, i + 1, i - w),
                (p + width, i - 1, i + w),
                (p + width + 1, i + 1, i + w),
            ] {
                y[o] = (0.6 * l + 0.2 * (self.colours[dx].0 + self.colours[dy].0) + 0.5) as u8;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Kind;

    fn mark() -> Detection {
        Detection {
            id: "test".into(),
            kind: Kind::Logo,
            hash: String::new(),
            text: String::new(),
            frame: (160, 120),
            bbox: (12, 72, 40, 98),
            pixels: (72..98)
                .flat_map(|y| {
                    (12..40)
                        .filter(move |&x| x < 18 || !(78..92).contains(&y))
                        .map(move |x| y * 160 + x)
                })
                .collect(),
            manual: false,
            spans: vec![],
        }
    }

    #[test]
    fn a_stroke_over_a_flat_wall_is_exact_and_the_gap_is_untouched() {
        let logo = mark();
        let mut brush = Brush::new(&logo).unwrap();
        let (l, t, w, h) = brush.crop();
        let mut data = vec![128; w * h * 3 / 2];
        data[..w * h].fill(40);
        let gap = (83 - t) * w + 28 - l;
        data[gap] = 196;
        let clean = data.clone();
        for &p in &logo.pixels {
            let (x, y) = (p % 160 - l, p / 160 - t);
            data[y * w + x] = 235;
            data[w * h + y / 2 * w + (x & !1) + 1] = 192;
        }
        brush.apply(&mut data).unwrap();
        assert_eq!(data, clean);
        assert!(brush.apply(&mut data[1..]).is_err());
    }

    #[test]
    fn mismatched_or_edge_touching_masks_are_refused() {
        let mut d = mark();
        d.pixels.push(0);
        assert!(Brush::new(&d).is_none());
        let mut d = mark();
        d.bbox.0 = 0;
        assert!(Brush::new(&d).is_none());
    }
}
