//! Ways to fill a hole in a frame, shared by the removal methods.
//!
//! - `View`: a picture of part of the frame from another moment, such as the scene just before
//!   or just after a subtitle.
//! - `align`: a view, shifted strip by strip to line up with the scene around the hole now.
//!   Sharp, and current wherever the scene only moved.
//! - `patch`: where no view lines up, small patches of real texture copied from around the
//!   hole.
//! - `blend`: fits a fill into the frame so it meets the real picture with no seam, keeping
//!   the fill's own detail inside.

mod align;
mod patch;

pub(crate) use align::{align, Shift, REACH, STRIP};
pub(crate) use patch::patch;

use crate::mask::{chroma_mask, grow, Rect};
use crate::Frame;

/// A picture of part of the frame (`rect`, even edges) at time `t`, in seconds.
pub(crate) struct View {
    pub(crate) rect: Rect,
    pub(crate) t: f64,
    /// Luma, `rect` width by height; chroma, interleaved (Cb, Cr) at half size.
    y: Vec<u8>,
    uv: Vec<u8>,
}

impl View {
    /// `rect` of a frame.
    pub(crate) fn of(f: &Frame, rect: Rect) -> View {
        let (x0, y0, x1, y1) = rect;
        let y = (y0..y1)
            .flat_map(|y| &f.y[y * f.w + x0..y * f.w + x1])
            .copied()
            .collect();
        let uv = (y0 / 2..y1 / 2)
            .flat_map(|j| &f.uv[j * f.w + x0..j * f.w + x1])
            .copied()
            .collect();
        View {
            rect,
            t: f.pts.seconds(),
            y,
            uv,
        }
    }

    /// `rect` of full-frame planes (`w` wide).
    pub(crate) fn of_planes(y: &[u8], uv: &[u8], w: usize, rect: Rect, t: f64) -> View {
        let (x0, y0, x1, y1) = rect;
        let y = (y0..y1)
            .flat_map(|r| &y[r * w + x0..r * w + x1])
            .copied()
            .collect();
        let uv = (y0 / 2..y1 / 2)
            .flat_map(|j| &uv[j * w + x0..j * w + x1])
            .copied()
            .collect();
        View { rect, t, y, uv }
    }

    /// Luma and chroma (Y, Cb, Cr) at a frame pixel inside the view.
    #[inline]
    pub(crate) fn at(&self, x: usize, y: usize) -> [u8; 3] {
        let (x0, y0, x1, _) = self.rect;
        let c = (y / 2 - y0 / 2) * (x1 - x0) + (x - x0) / 2 * 2;
        [
            self.y[(y - y0) * (x1 - x0) + x - x0],
            self.uv[c],
            self.uv[c + 1],
        ]
    }

    /// Luma at a frame position (fractional, clamped to the view), interpolated.
    pub(crate) fn sample_y(&self, gx: f32, gy: f32) -> f32 {
        let (x0, y0, x1, y1) = self.rect;
        bilinear(
            &self.y,
            1,
            0,
            x1 - x0,
            y1 - y0,
            gx - x0 as f32,
            gy - y0 as f32,
        )
    }

    /// Chroma `k` (0 = Cb, 1 = Cr) at a frame position, interpolated.
    pub(crate) fn sample_uv(&self, gx: f32, gy: f32, k: usize) -> f32 {
        let (x0, y0, x1, y1) = self.rect;
        bilinear(
            &self.uv,
            2,
            k,
            (x1 - x0) / 2,
            (y1 - y0) / 2,
            (gx - x0 as f32) * 0.5,
            (gy - y0 as f32) * 0.5,
        )
    }
}

/// Bilinear lookup in a `w` by `h` plane of `step`-byte pixels (channel `k`), clamped.
fn bilinear(p: &[u8], step: usize, k: usize, w: usize, h: usize, x: f32, y: f32) -> f32 {
    let (x, y) = (x.clamp(0.0, (w - 1) as f32), y.clamp(0.0, (h - 1) as f32));
    let (ix, iy) = (
        (x as usize).min(w.saturating_sub(2)),
        (y as usize).min(h.saturating_sub(2)),
    );
    let (fx, fy) = (
        (x - ix as f32).clamp(0.0, 1.0),
        (y - iy as f32).clamp(0.0, 1.0),
    );
    let v = |x: usize, y: usize| p[(y.min(h - 1) * w + x.min(w - 1)) * step + k] as f32;
    (v(ix, iy) * (1.0 - fx) + v(ix + 1, iy) * fx) * (1.0 - fy)
        + (v(ix, iy + 1) * (1.0 - fx) + v(ix + 1, iy + 1) * fx) * fy
}

/// A fill for a box: luma (box width by height) and Cb, Cr (half size each).
pub(crate) struct Fill {
    pub(crate) y: Vec<f32>,
    pub(crate) u: Vec<f32>,
    pub(crate) v: Vec<f32>,
}

/// How far the frame and the fill may differ just outside the hole and still be blended in
/// fully (luma, chroma): bigger is left alone, so a sharp edge right at the hole's border
/// can't bleed a halo into it.
const BLEND_LUMA: f32 = 24.0;
const BLEND_CHROMA: f32 = 16.0;
/// Relaxation passes per level when blending.
const BLEND_STEPS: usize = 4;

/// Write `fill` into the masked pixels of box `rect`, blended: just outside the mask the frame
/// and fill differ by some amount; that difference is spread over the hole as smoothly as
/// possible and added to the fill. The result meets the frame exactly at the mask's edge
/// (no seam), while inside it keeps the fill's edges and texture.
pub(crate) fn blend(f: &mut Frame, (x0, y0, x1, y1): Rect, mask: &[bool], fill: &Fill) {
    let (w, sw, sh) = (f.w, x1 - x0, y1 - y0);
    let known: Vec<bool> = mask.iter().map(|&m| !m).collect();
    let luma = |k: usize| (y0 + k / sw) * w + x0 + k % sw;
    let mut dy: Vec<f32> = (0..sw * sh)
        .map(|k| {
            if known[k] {
                (f.y[luma(k)] as f32 - fill.y[k]).clamp(-BLEND_LUMA, BLEND_LUMA)
            } else {
                0.0
            }
        })
        .collect();

    // Chroma: grown by one chroma pixel, to catch the colour bleed 4:2:0 video leaves around
    // a sharp plate.
    let (cw, ch) = (sw / 2, sh / 2);
    let mask_c = grow(&chroma_mask(mask, sw, sh), cw, ch, 1);
    let known_c: Vec<bool> = mask_c.iter().map(|&m| !m).collect();
    let chroma = |kc: usize| (y0 / 2 + kc / cw) * w + x0 + 2 * (kc % cw);
    let diff = |k: usize, plane: &[f32]| -> Vec<f32> {
        (0..cw * ch)
            .map(|kc| {
                if known_c[kc] {
                    (f.uv[chroma(kc) + k] as f32 - plane[kc]).clamp(-BLEND_CHROMA, BLEND_CHROMA)
                } else {
                    0.0
                }
            })
            .collect()
    };
    let (mut du, mut dv) = (diff(0, &fill.u), diff(1, &fill.v));
    // The three planes are independent: solve them at once.
    std::thread::scope(|s| {
        s.spawn(|| harmonic(&mut du, &known_c, cw, ch, BLEND_STEPS));
        s.spawn(|| harmonic(&mut dv, &known_c, cw, ch, BLEND_STEPS));
        harmonic(&mut dy, &known, sw, sh, BLEND_STEPS);
    });

    let clamp = |v: f32| v.round().clamp(0.0, 255.0) as u8;
    for k in (0..sw * sh).filter(|&k| mask[k]) {
        f.y[luma(k)] = clamp(fill.y[k] + dy[k]);
    }
    for kc in (0..cw * ch).filter(|&kc| mask_c[kc]) {
        let c = chroma(kc);
        f.uv[c] = clamp(fill.u[kc] + du[kc]);
        f.uv[c + 1] = clamp(fill.v[kc] + dv[kc]);
    }
}

/// Fill the unknown values of `v` (w by h) with the smoothest surface through the known ones:
/// start from a half-size solve, then relax `steps` times.
pub(crate) fn harmonic(v: &mut [f32], known: &[bool], w: usize, h: usize, steps: usize) {
    if !known.iter().any(|&k| k) || known.iter().all(|&k| k) {
        return;
    }
    if w > 8 && h > 8 {
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let (mut cv, mut ck, mut n) = (
            vec![0.0f32; cw * ch],
            vec![false; cw * ch],
            vec![0.0f32; cw * ch],
        );
        for y in 0..h {
            for x in (0..w).filter(|&x| known[y * w + x]) {
                let c = (y / 2) * cw + x / 2;
                cv[c] += v[y * w + x];
                n[c] += 1.0;
                ck[c] = true;
            }
        }
        (0..cw * ch).filter(|&c| ck[c]).for_each(|c| cv[c] /= n[c]);
        harmonic(&mut cv, &ck, cw, ch, steps);
        for y in 0..h {
            for x in (0..w).filter(|&x| !known[y * w + x]) {
                v[y * w + x] = cv[(y / 2) * cw + x / 2];
            }
        }
    } else {
        let (s, n) = (0..w * h)
            .filter(|&i| known[i])
            .fold((0.0, 0.0), |(s, n), i| (s + v[i], n + 1.0));
        (0..w * h).filter(|&i| !known[i]).for_each(|i| v[i] = s / n);
    }
    // Relax: each unknown value moves past the average of its neighbours (over-relaxation).
    let unknown: Vec<(usize, usize)> = (0..h)
        .flat_map(|y| (0..w).map(move |x| (x, y)))
        .filter(|&(x, y)| !known[y * w + x])
        .collect();
    for _ in 0..steps {
        for &(x, y) in &unknown {
            let i = y * w + x;
            let (mut s, mut n) = (0.0, 0.0);
            for (ok, j) in [
                (x > 0, i.wrapping_sub(1)),
                (x + 1 < w, i + 1),
                (y > 0, i.wrapping_sub(w)),
                (y + 1 < h, i + w),
            ] {
                if ok {
                    s += v[j];
                    n += 1.0;
                }
            }
            v[i] += 1.5 * (s / n - v[i]);
        }
    }
}
