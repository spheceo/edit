//! Share the fixed-logo directional brush between subtitles and publisher
//! marks. Store a tight crop and a one-block margin. Never fetch neighbours
//! from a different shot or write to an entire search rectangle.

use crate::{fixed::Brush, mask::Rect, Frame};

pub(super) fn bounds(points: &[usize], w: usize) -> Option<Rect> {
    let &p = points.first()?;
    let mut r = (p % w, p / w, p % w + 1, p / w + 1);
    for &p in points {
        let (x, y) = (p % w, p / w);
        r = (r.0.min(x), r.1.min(y), r.2.max(x + 1), r.3.max(y + 1));
    }
    Some(r)
}

pub(super) fn pad((l, t, r, b): Rect, d: usize, (w, h): (usize, usize)) -> Rect {
    (
        l.saturating_sub(d).max(2),
        t.saturating_sub(d).max(2),
        (r + d).min(w - 2),
        (b + d).min(h - 2),
    )
}

// Grow the measured strokes and any offset shadow, locally. A whole 4K
// picture for each subtitle would use more memory than all its ink.
pub(super) fn expand(
    points: &[usize],
    size: (usize, usize),
    before: usize,
    after: usize,
) -> Vec<usize> {
    let (w, _) = size;
    let Some(rect) = bounds(points, w) else {
        return vec![];
    };
    let (l, t, r, b) = pad(rect, before.max(after), size);
    if l >= r || t >= b {
        return vec![];
    }
    let width = r - l;
    let mut used = vec![false; width * (b - t)];
    for &p in points {
        let (x, y) = (p % w, p / w);
        let left = x.saturating_sub(before).max(l);
        let right = (x + after + 1).min(r);
        if left >= right {
            continue;
        }
        for j in y.saturating_sub(before).max(t)..(y + after + 1).min(b) {
            let i = (j - t) * width;
            used[i + (left - l)..i + (right - l)].fill(true);
        }
    }
    used.into_iter()
        .enumerate()
        .filter(|(_, on)| *on)
        .map(|(i, _)| (t + i / width) * w + l + i % width)
        .collect()
}

#[derive(Clone)]
pub(super) struct Patch {
    pub rect: Rect,
    brush: Brush,
    data: Vec<u8>,
}

impl Patch {
    // Never turn a sparse logo (even a large one) into a rectangular repair.
    pub fn block(&self) -> Option<Rect> {
        let (x, y, w, h) = self.brush.crop();
        if w.min(h) < 64 || w.max(h) > w.min(h) * 2 {
            return None;
        }
        let n = w.min(h) / 24;
        let dense =
            (n..h / 2 - n).all(|j| (n..w / 2 - n).all(|i| self.brush.covers(j * (w / 2) + i)));
        dense.then_some((x + 2, y + 2, x + w - 2, y + h - 2))
    }
    pub fn covers(&self, x: usize, y: usize) -> bool {
        let (x0, y0, w, _) = self.brush.crop();
        self.brush.covers((y - y0) / 2 * (w / 2) + (x - x0) / 2)
    }
    pub fn new(size: (usize, usize), points: &[usize]) -> Option<Self> {
        let rect = bounds(points, size.0)?;
        let brush = Brush::masked(size, rect, points)?;
        Some(Self {
            rect,
            brush,
            data: Vec::new(),
        })
    }
    pub fn apply(&mut self, f: &mut Frame) -> Result<(), String> {
        self.apply_at(f, (0, 0))
    }
    pub(super) fn apply_at(
        &mut self,
        f: &mut Frame,
        (dx, dy): (isize, isize),
    ) -> Result<(), String> {
        let (x, y, w, h) = self.brush.crop();
        let (Some(x), Some(y)) = (x.checked_add_signed(dx), y.checked_add_signed(dy)) else {
            return Err("Patch outside the picture".into());
        };
        if x + w > f.w || y + h > f.h || !(x | y).is_multiple_of(2) {
            return Err("Patch needs a valid NV12 origin".into());
        }
        self.data.resize(w * h * 3 / 2, 0);
        let (luma, chroma) = self.data.split_at_mut(w * h);
        for (plane, row, dst) in [(&f.y, y, luma), (&f.uv, y / 2, chroma)] {
            for (j, line) in dst.chunks_exact_mut(w).enumerate() {
                let start = (row + j) * f.w + x;
                line.copy_from_slice(&plane[start..start + w]);
            }
        }
        self.brush.apply(&mut self.data)?;
        let (luma, chroma) = self.data.split_at(w * h);
        for (plane, row, src) in [(&mut f.y, y, luma), (&mut f.uv, y / 2, chroma)] {
            for (j, line) in src.chunks_exact(w).enumerate() {
                let start = (row + j) * f.w + x;
                plane[start..start + w].copy_from_slice(line);
            }
        }
        Ok(())
    }
    pub fn texture(&self, f: &mut Frame, plates: &[Rect]) {
        super::texture::apply(f, self.rect, false, |x, y| {
            if plates
                .iter()
                .any(|&(l, t, r, b)| l <= x && x < r && t <= y && y < b)
            {
                return false;
            }
            self.covers(x, y)
        });
    }
}
