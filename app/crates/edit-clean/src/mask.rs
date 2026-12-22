//! Pixel masks and boxes, shared by detection and removal.

use crate::Frame;

/// A box in frame pixels: (x0, y0, x1, y1), end exclusive.
pub(crate) type Rect = (usize, usize, usize, usize);

/// Whether two boxes overlap or share an edge.
pub(crate) fn touches(a: Rect, b: Rect) -> bool {
    a.0 <= b.2 && b.0 <= a.2 && a.1 <= b.3 && b.1 <= a.3
}

/// Whether two boxes overlap (sharing an edge isn't enough).
pub(crate) fn overlaps(a: Rect, b: Rect) -> bool {
    a.0 < b.2 && b.0 < a.2 && a.1 < b.3 && b.1 < a.3
}

/// The smallest box around both.
pub(crate) fn union(a: Rect, b: Rect) -> Rect {
    (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3))
}

/// Indices of `pixels` grown by `r` in every direction (including the pixels themselves).
pub(crate) fn grow_set(pixels: &[usize], w: usize, h: usize, r: usize) -> Vec<usize> {
    let mut on = vec![false; w * h];
    for &i in pixels {
        let (x, y) = (i % w, i / w);
        for yy in y.saturating_sub(r)..(y + r + 1).min(h) {
            on[yy * w + x.saturating_sub(r)..yy * w + (x + r + 1).min(w)].fill(true);
        }
    }
    (0..w * h).filter(|&i| on[i]).collect()
}

/// A wide, neutral-black rectangle clipped by the bottom of the shot, with a straight top edge.
/// A source censor like this can run right through a loose manual removal box. Require both
/// sides inside the frame and a steep change in coverage at the top, which rules out letterbox
/// bars, irregular dark scenery and caption plates up in the picture.
pub(crate) fn bottom_censor(f: &Frame) -> Option<Rect> {
    let (w, h) = (f.w, f.h);
    let black = |x: usize, y: usize| {
        let uv = (y / 2) * w + (x & !1);
        f.y[y * w + x] <= 23 && f.uv[uv].abs_diff(128) <= 8 && f.uv[uv + 1].abs_diff(128) <= 8
    };
    let y = h.checked_sub(2)?;
    let mut best = (0, 0);
    let mut start = 0;
    for x in 0..=w {
        if x < w && black(x, y) {
            continue;
        }
        if start > 0 && x < w && x - start > best.1 - best.0 {
            best = (start, x);
        }
        start = x + 1;
    }
    let (x0, x1) = best;
    if x1 - x0 < (w / 8).max(16) {
        return None;
    }
    let sample_black = |y| (x0..x1).step_by(4).filter(|&x| black(x, y)).count();
    let samples = (x1 - x0).div_ceil(4);
    let top = (h * 2 / 3..y)
        .rev()
        .find(|&row| sample_black(row) * 10 < samples * 9)?
        + 1;
    let edge = (h / 270).max(2);
    if h - top < (h / 90).max(6) || sample_black(top.saturating_sub(edge)) * 4 >= samples * 3 {
        return None;
    }
    // Include the compressed edge, on whole chroma pixels.
    Some((
        x0.saturating_sub(edge) & !1,
        top.saturating_sub(edge) & !1,
        (x1 + edge + 1).min(w) & !1,
        h,
    ))
}
