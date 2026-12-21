//! Pixel masks and boxes, shared by detection and removal.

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
