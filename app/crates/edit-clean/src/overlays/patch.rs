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
    grow(points, size, [before, before, after, after])
}

/// `expand` by its own distance to the left, top, right and bottom.
fn grow(points: &[usize], size: (usize, usize), [left, up, right, down]: [usize; 4]) -> Vec<usize> {
    let (w, _) = size;
    let Some(rect) = bounds(points, w) else {
        return vec![];
    };
    let (l, t, r, b) = pad(rect, left.max(up).max(right).max(down), size);
    if l >= r || t >= b {
        return vec![];
    }
    let width = r - l;
    let mut used = vec![false; width * (b - t)];
    for &p in points {
        let (x, y) = (p % w, p / w);
        let from = x.saturating_sub(left).max(l);
        let to = (x + right + 1).min(r);
        if from >= to {
            continue;
        }
        for j in y.saturating_sub(up).max(t)..(y + down + 1).min(b) {
            let i = (j - t) * width;
            used[i + (from - l)..i + (to - l)].fill(true);
        }
    }
    used.into_iter()
        .enumerate()
        .filter(|(_, on)| *on)
        .map(|(i, _)| (t + i / width) * w + l + i % width)
        .collect()
}

/// Takes in the soft shadow cast by a pop-up's lettering. The mask ends where
/// its outline does, and a fill started inside the shadow smears it over the
/// whole line. Each side is measured on its own, as the shadow leans to one:
/// how far the picture stays darker than a little further out, over most
/// letters and frames. Without a shadow the mask is unchanged.
pub(super) fn with_shadow(frames: &[&Frame], points: Vec<usize>) -> Vec<usize> {
    let Some(f) = frames.first() else {
        return points;
    };
    let (w, h) = (f.w, f.h);
    let most = (h / 45).max(4);
    let far = most + 2;
    let Some((l, t, r, b)) = bounds(&points, w) else {
        return points;
    };
    let (width, height) = (r - l, b - t);
    let mut used = vec![false; width * height];
    for &p in &points {
        used[(p / w - t) * width + p % w - l] = true;
    }
    let masked = |x: usize, y: usize| {
        (l..r).contains(&x) && (t..b).contains(&y) && used[(y - t) * width + x - l]
    };
    let step = frames.len().div_ceil(8);
    let sides = [(-1, 0), (0, -1), (1, 0), (0, 1)].map(|(dx, dy): (isize, isize)| {
        let at = |x: usize, y: usize, d: usize| {
            let x = x.checked_add_signed(dx * d as isize).filter(|&x| x < w)?;
            let y = y.checked_add_signed(dy * d as isize).filter(|&y| y < h)?;
            Some((x, y))
        };
        // The outside of the lettering, clear of the next letter.
        let edges = points
            .iter()
            .map(|p| (p % w, p / w))
            .filter(|&(x, y)| (1..=far).all(|d| at(x, y, d).is_some_and(|(x, y)| !masked(x, y))))
            .collect::<Vec<_>>();
        if edges.len() < most {
            return 0;
        }
        let every = edges.len().div_ceil(512);
        let darker = |d: usize| {
            let mut by = Vec::new();
            for &(x, y) in edges.iter().step_by(every) {
                let (Some((x0, y0)), Some((x1, y1))) = (at(x, y, d), at(x, y, far)) else {
                    continue;
                };
                for f in frames.iter().step_by(step) {
                    by.push(i16::from(f.y[y1 * w + x1]) - i16::from(f.y[y0 * w + x0]));
                }
            }
            let middle = by.len() / 2;
            *by.select_nth_unstable(middle).1
        };
        if darker(1) < 8 {
            return 0;
        }
        (1..=most).take_while(|&d| darker(d) >= 2).count() + 1
    });
    if sides == [0; 4] {
        return points;
    }
    grow(&points, (w, h), sides)
}

#[derive(Clone)]
pub(super) struct Patch {
    pub rect: Rect,
    width: usize,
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
            width: size.0,
            brush,
            data: Vec::new(),
        })
    }
    /// The picture's.
    pub fn width(&self) -> usize {
        self.width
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
