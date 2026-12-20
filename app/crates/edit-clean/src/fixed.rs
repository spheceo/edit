//! Find a fixed, opaque corner bug on moving footage without reading every subtitle.
//! Look for the ink that keeps its colour across sparse samples while its background
//! changes. Group nearby strokes (including coloured registration marks), but only
//! cover the strokes and their compression fringe. A locked shot or a strip such
//! as a clock is not enough evidence to repair pixels.

mod brush;
pub use brush::Brush;

use crate::mask::grow_set;
use crate::{Detection, Frame, Kind};

/// Samples have to show both the ink and changes in the adjacent picture.
pub fn fixed_logo(samples: &[Frame]) -> Option<Detection> {
    let first = samples.first()?;
    let (w, h) = (first.w, first.h);
    let len = w.checked_mul(h)?;
    if samples.len() < 6
        || samples.len() > 64
        || w < 64
        || h < 64
        || !w.is_multiple_of(2)
        || !h.is_multiple_of(2)
        || samples
            .iter()
            .any(|s| (s.w, s.h) != (w, h) || s.y.len() != len || s.uv.len() != len / 2)
    {
        return None;
    }
    let unit = w.min(h);
    let cell = (unit / 60).max(4);
    let (cols, rows) = (w.div_ceil(cell), h.div_ceil(cell));
    let mut ink = vec![vec![]; cols * rows];
    let mut motion = vec![0usize; cols * rows];
    let n = samples.len() as u32;
    for y in 0..h {
        if y >= h / 3 && y < h - h / 3 {
            continue;
        }
        for x in (0..w / 3).chain(w - w / 3..w) {
            let i = y * w + x;
            let tile = y / cell * cols + x / cell;
            let (mut total, mut squares) = (0u32, 0u32);
            for f in samples {
                let v = u32::from(f.y[i]);
                total += v;
                squares += v * v;
            }
            let variance = squares * n - total * total;
            if variance > (16 * n).pow(2) {
                motion[tile] += 1;
            }
            if variance > (8 * n).pow(2) {
                continue;
            }
            let uv = y / 2 * w + (x & !1);
            let coloured = || {
                (uv..=uv + 1).any(|u| {
                    let (mut lo, mut hi) = (255, 0);
                    for f in samples {
                        lo = lo.min(f.uv[u]);
                        hi = hi.max(f.uv[u]);
                    }
                    hi - lo <= 32 && (lo >= 149 || hi <= 107)
                })
            };
            if total >= 143 * n || coloured() {
                ink[tile].push(i);
            }
        }
    }

    // Join the pieces of a single logotype. The coarse grid is only for grouping,
    // never a rectangular fill. An isolated chroma speck cannot start a group.
    let mut marks = Vec::new();
    let threshold = (cell * cell / 24).max(2);
    for seed in 0..ink.len() {
        if ink[seed].len() < threshold {
            continue;
        }
        let mut pixels = Vec::new();
        let mut queue = vec![seed];
        pixels.append(&mut ink[seed]);
        while let Some(t) = queue.pop() {
            let (tx, ty) = (t % cols, t / cols);
            for dy in ty.saturating_sub(3)..=(ty + 3).min(rows - 1) {
                for dx in tx.saturating_sub(3)..=(tx + 3).min(cols - 1) {
                    let j = dy * cols + dx;
                    if ink[j].len() >= threshold {
                        queue.push(j);
                        pixels.append(&mut ink[j]);
                    }
                }
            }
        }
        let (x0, y0, x1, y1) = bounds(&pixels, w, h);
        let (bw, bh) = (x1 - x0, y1 - y0);
        if bw < unit / 30
            || bh < unit / 30
            || bw > 3 * bh
            || bh > 3 * bw
            || bw > w / 4
            || bh > h / 4
            || pixels.len() * 18 < bw * bh
            || pixels.len() * 10 > 9 * bw * bh
        {
            continue;
        }
        let mut moving = 0;
        for row in (y0 / cell).saturating_sub(1)..=(y1 / cell + 1).min(rows - 1) {
            for col in (x0 / cell).saturating_sub(1)..=(x1 / cell + 1).min(cols - 1) {
                moving += motion[row * cols + col];
            }
        }
        if moving * 5 < bw * bh {
            continue;
        }
        marks.push(pixels);
    }
    // Never guess which mark to remove when two independent candidates remain.
    if marks.len() != 1 {
        return None;
    }
    let ink = marks.pop()?;
    let pixels = grow_set(&ink, w, h, unit.div_ceil(270));
    let pixels = align_strokes(&pixels, w, h);
    let bbox = bounds(&pixels, w, h);
    let hash = crate::detect::fingerprint(&["fixed", &format!("{bbox:?}")]);
    Some(Detection {
        kind: Kind::Logo,
        id: "logo1".into(),
        hash,
        text: String::new(),
        bbox,
        frame: (w, h),
        pixels,
        spans: vec![],
        manual: false,
    })
}

fn bounds(px: &[usize], w: usize, h: usize) -> (usize, usize, usize, usize) {
    px.iter().fold((w, h, 0, 0), |(l, t, r, b), &i| {
        let (x, y) = (i % w, i / w);
        (l.min(x), t.min(y), r.max(x + 1), b.max(y + 1))
    })
}

// Cover a full chroma sample at the fringe. Close seams one or two blocks wide
// inside thick letters, where isolated dark pixels would puncture a bright scene.
fn align_strokes(pixels: &[usize], width: usize, height: usize) -> Vec<usize> {
    let (w, h) = (width / 2, height / 2);
    let mut cells = vec![false; w * h];
    for &p in pixels {
        cells[p / width / 2 * w + p % width / 2] = true;
    }
    let gap = (width.min(height) / 540).clamp(1, 2);
    for step in [1, w] {
        for i in 0..cells.len() {
            if !cells[i] {
                continue;
            }
            let room = if step == 1 {
                w - 1 - i % w
            } else {
                h - 1 - i / w
            };
            for n in 1..=(gap + 1).min(room) {
                if cells[i + n * step] {
                    for k in 1..n {
                        cells[i + k * step] = true;
                    }
                    break;
                }
            }
        }
    }
    let mut result = Vec::with_capacity(pixels.len());
    for (i, filled) in cells.into_iter().enumerate() {
        if filled {
            let p = i / w * 2 * width + i % w * 2;
            result.extend([p, p + 1, p + width, p + width + 1]);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Time;

    fn footage() -> Vec<Frame> {
        (0..12)
            .map(|k| Frame {
                w: 320,
                h: 192,
                y: vec![20 + k * 10; 320 * 192],
                uv: vec![128; 320 * 96],
                pts: Time {
                    value: k as i64,
                    scale: 1,
                },
            })
            .collect()
    }
    fn mark(f: &mut Frame, x: usize, y: usize) {
        for row in 0..32 {
            for col in 0..32 {
                let i = (y + row) * 320 + x + col;
                if col < 4 || row < 4 || (12..16).contains(&col) {
                    f.y[i] = 232;
                } else if row >= 28 && col >= 24 {
                    f.y[i] = 64;
                    f.uv[(y + row) / 2 * 320 + (x + col) / 2 * 2 + 1] = 186;
                }
            }
        }
    }
    #[test]
    fn selects_ink_in_any_corner_and_keeps_the_picture_between_strokes() {
        for (x, y) in [(12, 12), (274, 12), (12, 146), (274, 146)] {
            let mut frames = footage();
            for f in &mut frames {
                mark(f, x, y);
            }
            let d = fixed_logo(&frames).unwrap();
            assert!(d.pixels.contains(&((y + 31) * 320 + x + 31)));
            assert!(d.pixels.contains(&(y * 320 + x + 10)));
            assert!(!d.pixels.contains(&((y + 18) * 320 + x + 23)));
        }
    }
    #[test]
    fn leaves_still_footage_clocks_transient_and_ambiguous_marks_alone() {
        let mut frames = footage();
        assert!(fixed_logo(&frames).is_none());
        for f in &mut frames {
            f.y[8 * 320 + 5..8 * 320 + 81].fill(215);
        }
        assert!(fixed_logo(&frames).is_none());
        for f in &mut frames[..6] {
            mark(f, 10, 145);
        }
        assert!(fixed_logo(&frames).is_none());
        for f in &mut frames {
            mark(f, 10, 145);
            mark(f, 268, 10);
        }
        assert!(fixed_logo(&frames).is_none());
        assert!(fixed_logo(&vec![frames[0].clone(); 10]).is_none());
        frames[1].uv.clear();
        assert!(fixed_logo(&frames).is_none());
    }
}
