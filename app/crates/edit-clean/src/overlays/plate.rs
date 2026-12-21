//! Captions on a dark plate need two masks. Look for four long, straight
//! changes in luminance near the lettering. Estimate transmission from
//! pixels either side of its edges, leaving the moving background visible.
//! When the backing is opaque, there is no stable inverse.

use crate::{mask::Rect, Frame};
#[derive(Debug, Clone)]
pub(super) struct Plate {
    pub rect: Rect,
    pub transmit: f32,
}
#[derive(Debug, Copy, Clone)]
struct Boundary {
    at: usize,
    score: f32,
    fraction: f32,
}
fn edge(
    samples: &[Frame],
    fixed: (usize, usize),
    pos: usize,
    vertical: bool,
    outer: bool,
) -> Boundary {
    let w = samples[0].w;
    let d = (samples[0].h / 300).max(2);
    let mut total = 0;
    let mut votes = 0.;
    let mut ratios = Vec::new();
    let at = pos.clamp(d, if vertical { w - d } else { samples[0].h - d });
    let density = (fixed.1 - fixed.0).div_ceil(180).max(1);
    let offset = if vertical { 1 } else { w };
    for f in samples.iter().step_by(samples.len().div_ceil(6)) {
        for j in (fixed.0..fixed.1).step_by(density) {
            let p = if vertical { j * w + at } else { at * w + j };
            let read = |r| {
                if !outer {
                    (f.y[p - r * offset], f.y[p + (r - 1) * offset])
                } else {
                    (f.y[p + (r - 1) * offset], f.y[p - r * offset])
                }
            };
            let (a, b) = read(d);
            let (c, e) = read(1);
            let diff = (a as f32 - b as f32) * 0.60 + (c as f32 - e as f32) * 0.40;
            total += 1;
            if b > 130 && a < 135 {
                continue;
            }
            let refval = ((a.max(b) as f32 - 16.) * 0.25).max(5.);
            votes += (diff / refval).clamp(-1., 1.) + (c as f32 - e as f32) * 0.0015;
            if a > 36 && b < a {
                ratios.push((b as f32 - 16.) / (a as f32 - 16.));
            }
        }
    }
    let m = ratios.len() / 2;
    let fraction = if m == 0 {
        1.
    } else {
        *ratios.select_nth_unstable_by(m, f32::total_cmp).1
    };
    Boundary {
        at,
        score: votes / (total.max(1) as f32),
        fraction,
    }
}
pub(super) fn measure(samples: &[Frame], rect: Rect, guide: Option<Rect>) -> Option<Plate> {
    let f = &samples[0];
    let (w, h) = (f.w, f.h);
    let (l, t, r, b) = rect;
    let pad = h / 25;
    let get = |lo, hi, fixed, vertical, outer| {
        let cmp = (lo..hi).map(|i| edge(samples, fixed, i, vertical, outer));
        cmp.max_by(|a, b| a.score.total_cmp(&b.score))
    };
    // Search outside the full stroke extent. The edge of a letter inside
    // the line can be much stronger than the edge of a real backing.
    let top = get(t.saturating_sub(pad), t + 1, (l, r), false, false)?;
    let bot = get(b, b + pad, (l, r), false, true)?;
    if top.at >= bot.at || top.score.min(bot.score) < 0.40 || bot.at - top.at > h / 4 {
        return None;
    }
    let mid = (top.at, bot.at);
    let sides = |outer: bool| {
        let start = if outer { r } else { l.saturating_sub(2 * pad) };
        let end = if outer { r + 2 * pad } else { l + 1 };
        let through = (bot.fraction.min(0.85) + top.fraction.min(0.85)) * 0.5;
        let score =
            |edge: &Boundary| edge.score - 0.5 * ((edge.fraction - through).abs() - 0.14).max(0.);
        (start..end)
            .map(|pos| edge(samples, mid, pos, true, outer))
            .max_by(|a, b| score(a).total_cmp(&score(b)))
    };
    let left = sides(false)?;
    let right = sides(true)?;
    if left.at >= right.at
        || left.score.min(right.score) < 0.35
        || guide.map_or_else(
            || (left.at + right.at).abs_diff(w) > w / 12,
            |(x0, y0, x1, y1)| left.at < x0 || top.at < y0 || right.at > x1 || bot.at > y1,
        )
    {
        return None;
    }
    let mut fractions = [left.fraction, right.fraction, top.fraction, bot.fraction];
    fractions.sort_unstable_by(f32::total_cmp);
    let transmit = (fractions[1] + fractions[2]) * 0.5;
    if transmit > 0.82 {
        return None;
    }
    if transmit < 0.22 {
        // A black backing has a continuous inside edge. An outline only
        // darkens the tops and bottoms of individual letters.
        let inside = (h / 500).max(1).min((bot.at - top.at - 1) / 2);
        let mut dark = 0;
        let mut total = 0;
        for frame in samples.iter().step_by(samples.len().div_ceil(5)) {
            for y in [top.at + inside, bot.at - 1 - inside] {
                for x in (left.at..right.at).step_by(3) {
                    total += 1;
                    dark += usize::from(frame.y[y * w + x] < 73);
                }
            }
        }
        if dark * 4 < 3 * total {
            return None;
        }
    }
    Some(Plate {
        rect: (left.at, top.at, right.at, bot.at),
        // Very dark translucent plates only invert safely if all four
        // boundaries agree. Otherwise gain would amplify codec noise.
        transmit: if transmit < 0.22 && fractions[3] - fractions[0] > 0.055 {
            0.
        } else {
            transmit
        },
    })
}

impl Plate {
    pub fn opaque(&self) -> bool {
        self.transmit < 0.12
    }
    // Dark plates can amplify quantization errors by a factor of eight.
    // Shrink high-frequency noise according to the local signal variance.
    // Strong edges and everything beyond the four measured sides stay put.
    pub fn stabilize(&self, f: &mut Frame) {
        if self.transmit >= 0.22 {
            return;
        }
        let (l, t, r, b) = self.rect;
        let w = f.w;
        let noise = (2.2 / self.transmit).powi(2);
        let mut output = Vec::with_capacity((r - l) * (b - t));
        for y in t..b {
            for x in l..r {
                let i = y * w + x;
                let value = f.y[i] as f32;
                let mut sum = 0.;
                let mut squares = 0.;
                for begin in [i - w - 1, i - 1, i + w - 1] {
                    for &p in &f.y[begin..begin + 3] {
                        let v = p as f32 - value;
                        sum += v;
                        squares += v * v;
                    }
                }
                let mean = sum / 9.;
                let variance = squares / 9. - mean * mean;
                output.push((value + mean * noise / (noise + variance) + 0.5) as u8);
            }
        }
        for (row, line) in output.chunks_exact(r - l).enumerate() {
            f.y[(row + t) * w + l..(row + t) * w + r].copy_from_slice(line);
        }
    }
    pub fn restore(&self, f: &mut Frame) {
        if self.opaque() {
            return;
        }
        let (l, t, r, b) = self.rect;
        let gain = 1. / self.transmit;
        // The publisher's black point need not be neutral after grading.
        // Estimate the remaining level shift from clean edge crossings on
        // this frame. Reject glyphs and real scene edges.
        for channel in 0usize..3 {
            let (plane, step, base) = if channel == 0 {
                (&mut f.y, 1, 16.)
            } else {
                (&mut f.uv, 2, 128.)
            };
            let x0 = l / step * step + channel.saturating_sub(1);
            let (start, end) = (t / step, b / step);
            // Subsampled chroma straddles the edge of a dark plate.
            let gain = if channel != 0 && self.transmit < 0.22 {
                gain.min(3.5)
            } else {
                gain
            };
            let d = (f.h / 200 / step).max(2);
            let mut errors = Vec::new();
            if start > d && end + d < f.h / step && end > start + 2 * d {
                for x in (x0..r).step_by(4) {
                    for (a, b) in [(start - d, start + d), (end + d, end - d)] {
                        let outside = f32::from(plane[a * f.w + x]);
                        let restored = (f32::from(plane[b * f.w + x]) - base) * gain + base;
                        let error = outside - restored;
                        if error.abs() < 18. {
                            errors.push(error);
                        }
                    }
                }
            }
            let mid = errors.len() / 2;
            let bias = if mid >= 10 {
                errors
                    .select_nth_unstable_by(mid, f32::total_cmp)
                    .1
                    .clamp(-8., 8.)
            } else {
                0.
            };
            for y in start..end {
                for x in (x0..r).step_by(step) {
                    let a = &mut plane[y * f.w + x];
                    *a = ((f32::from(*a) - base) * gain + base + bias + 0.5) as u8;
                }
            }
        }
    }
}
