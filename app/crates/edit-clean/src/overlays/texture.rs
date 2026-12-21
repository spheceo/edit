//! Recover fine grain on textured surfaces under a caption. Read short strips
//! immediately outside the mark. Recombine only their high-frequency residuals,
//! with a fixed scatter pattern, so the repair can't copy a crack in a road,
//! letters, or another object. Flat walls get no added texture. Do not use
//! pixels from a later frame or the other side of an edit.

use crate::{mask::Rect, Frame};

#[derive(Clone, Copy, Default)]
struct Surface {
    y: f32,
    u: f32,
    v: f32,
    grain: f32,
}

impl Surface {
    fn mix(a: Self, b: Self, t: f32) -> Self {
        let lerp = |a: f32, b: f32| a + (b - a) * t;
        Self {
            y: lerp(a.y, b.y),
            u: lerp(a.u, b.u),
            v: lerp(a.v, b.v),
            grain: lerp(a.grain, b.grain),
        }
    }
}

fn residual(f: &Frame, x: usize, y: usize) -> f32 {
    let p = y * f.w + x;
    let a = [p - 3, p + 3, p - 3 * f.w, p + 3 * f.w].map(|i| f.y[i] as f32);
    (f.y[p] as f32 - (a[0] + a[1] + a[2] + a[3]) * 0.25).clamp(-22., 22.)
}

fn strip(f: &Frame, x: usize, y: usize, depth: usize) -> Surface {
    let mut s = Surface::default();
    let mut n = 0f32;
    for j in (y..y + depth).step_by(2) {
        for i in (x.saturating_sub(32).max(3)..(x + 32).min(f.w - 3)).step_by(3) {
            let c = (j / 2) * f.w + (i & !1);
            s.y += f.y[j * f.w + i] as f32;
            s.u += f.uv[c] as f32;
            s.v += f.uv[c + 1] as f32;
            s.grain += residual(f, i, j).abs().min(18.);
            n += 1.;
        }
    }
    Surface::mix(Surface::default(), s, 1. / n.max(1.))
}

// Scramble phase, not colour. Identical input pixels give identical output
// at any time or frame rate, regardless of which worker processed them.
fn scatter(seed: &mut u32) -> usize {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 17;
    *seed ^= *seed << 5;
    (*seed >> 8) as usize
}

pub(super) fn apply(
    f: &mut Frame,
    (l, t, r, b): Rect,
    plate: bool,
    covered: impl Fn(usize, usize) -> bool,
) {
    if t < 32 || b + 16 > f.h || r < l + 32 || b < t + 12 {
        return;
    }
    // Each residual also reads three rows beyond the sampled strip.
    let depth = (f.h - b - 10).min(t - 10).min(24);
    // A caption along the bottom may leave only a few rows below it,
    // often occupied by camera text. Prefer a deeper, unobstructed upper strip.
    let up = if !plate && b + 55 > f.h {
        (t - 10).min(42)
    } else {
        depth
    };
    let edges = [t - 7 - up, b + 7];
    const STEP: usize = 16;
    let samples = (l..r + STEP)
        .step_by(STEP)
        .map(|x| [strip(f, x, edges[0], up), strip(f, x, edges[1], depth)])
        .collect::<Vec<_>>();
    if samples.iter().flatten().all(|s| s.grain < 1.) && !plate {
        return;
    }
    let stride = (r - l) / 3 + 2;
    let rows = (b - t) / 3 + 2;
    let mut seed = 721731;
    let mut pattern = Vec::with_capacity(stride * rows);
    for i in 0..stride * rows {
        let center = l + (i % stride) * 3;
        let mut pick = || {
            let x = (center + scatter(&mut seed) % 69)
                .saturating_sub(34)
                .clamp(3, f.w - 4);
            let side = if up == depth {
                scatter(&mut seed) % 2
            } else {
                usize::from(scatter(&mut seed) % (depth + up) >= up)
            };
            let y = edges[side] + scatter(&mut seed) % if side == 0 { up } else { depth };
            let scale = samples[(x.clamp(l, r) - l) / STEP][side].grain;
            let sign = if scatter(&mut seed).is_multiple_of(2) {
                1.
            } else {
                -1.
            };
            sign * (residual(f, x, y) / scale.max(1.5)).clamp(-2.6, 2.6)
        };
        pattern.push(0.61 * (pick() + pick()));
    }
    for y in t..b {
        let dy = y - t;
        let ty = (dy as f32 + 0.5) / (b - t) as f32;
        let edge_y = ((dy + 1).min(b - y) as f32 / 2.5).min(1.);
        for x in l..r {
            if !covered(x, y) {
                continue;
            }
            let p = y * f.w + x;
            let value = f.y[p] as f32;
            let dx = x - l;
            let k = dx / STEP;
            let tx = (dx % STEP) as f32 / STEP as f32;
            let [upper, lower] = [0, 1].map(|j| Surface::mix(samples[k][j], samples[k + 1][j], tx));
            let s = Surface::mix(upper, lower, ty);
            // White balance errors are amplified by the inverse plate.
            // Trust the strips only if they and the recovered pixel agree.
            if plate && x.is_multiple_of(2) && y.is_multiple_of(2) {
                let c = (y / 2) * f.w + x;
                for (i, a, b, mid) in [(c, upper.u, lower.u, s.u), (c + 1, upper.v, lower.v, s.v)] {
                    let v = f.uv[i] as f32;
                    let weight = (1.45 - (a - b).abs() / 8.).clamp(0., 0.92)
                        * (1.85 - (mid - v).abs() / 16.).clamp(0., 1.);
                    f.uv[i] = (v + weight * (mid - v) + 0.5) as u8;
                }
            }
            let same = (1.8 - (s.y - value).abs() / 26.).clamp(0., 1.);
            let agreement = (2.1 - (upper.y - lower.y).abs() / 30.).clamp(0., 1.);
            let grain = if plate {
                // Inverting the backing already amplifies the source grain.
                s.grain * 0.35
            } else {
                if up > depth {
                    (0.62 * upper.grain + 0.38 * lower.grain.min(2.6 * upper.grain + 0.8)).min(8.)
                } else {
                    s.grain.min(1.5 * upper.grain.min(lower.grain)) * 0.8
                }
            };
            let sigma = ((grain - 0.8) * 1.42).clamp(0., 14.) * same * agreement;
            if sigma < 0.5 {
                continue;
            }
            let texture = |d: usize, shift: usize| {
                let i = ((dy / d + shift) % (rows - 1)) * stride + (dx / d + shift) % (stride - 1);
                let sx = (dx % d) as f32 / d as f32;
                let sy = (dy % d) as f32 / d as f32;
                let a = pattern[i] * (1. - sx) + pattern[i + 1] * sx;
                let b = pattern[i + stride] * (1. - sx) + pattern[i + stride + 1] * sx;
                a * (1. - sy) + b * sy
            };
            let fine = pattern[(dx * 13 + dy * 49) % pattern.len()];
            let high = if up > depth {
                let grain = texture(4, 0) * 1.46 + texture(7, 9) * 0.76 + fine * 0.26;
                grain * (0.90 + (texture(14, 20) * 0.45).clamp(-0.47, 0.67))
            } else {
                0.3 * fine + texture(3, 0) * 1.22 + texture(6, 9) * 0.63
            };
            let edge_x = ((dx + 1).min(r - x) as f32 / 2.5).min(1.);
            f.y[p] = (value + (sigma * high).clamp(-23., 23.) * edge_x * edge_y + 0.5) as u8;
        }
    }
}
