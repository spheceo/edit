//! A translucent, drifting logo can cross an already blurred camera
//! header. Accept only compact, moving fine strokes over a smooth field.
//! Never brush a readable clock, a stationary corner mark or a hard edge.
use super::{
    drift,
    patch::{self, Patch},
    Region,
};
use crate::{mask::Rect, Frame};

fn radius(f: &Frame) -> usize {
    (f.h / 205).clamp(3, 9)
}

fn ridge(data: &[u8], i: usize, step: usize) -> i32 {
    let a = i32::from(data[i - step]);
    let b = i32::from(data[i + step]);
    let p = i32::from(data[i]);
    p - a.max(b)
}

// Bright, narrow lettering over defocused footage. A stationary scene
// feature or single line won't be sufficient to authorise any repair.
fn candidates(f: &Frame) -> Vec<Rect> {
    let (w, h) = (f.w, f.h);
    let d = radius(f);
    let cell = 3 * d;
    let (cols, rows) = (w.div_ceil(cell), (h / 4).div_ceil(cell));
    let mut hits = vec![0usize; cols * rows];
    let mut sharp = vec![0; hits.len()];
    for y in (d..h / 4).step_by(2) {
        for x in (d..w - d).step_by(2) {
            let p = y * w + x;
            let k = y / cell * cols + x / cell;
            let v = f.y[p];
            if v.abs_diff(f.y[p - 2]).max(v.abs_diff(f.y[p - 2 * w])) > 44 {
                sharp[k] += 1;
            }
            if (9..=42).contains(&ridge(&f.y, p, d).max(ridge(&f.y, p, d * w))) {
                hits[k] += 1;
            }
        }
    }
    for (i, t) in hits.iter_mut().enumerate() {
        if *t < (cell * cell / 42).max(3) || sharp[i] > 0 {
            *t = 0;
        }
    }
    let mut out = vec![];
    for seed in 0..hits.len() {
        if hits[seed] == 0 {
            continue;
        }
        let mut todo = vec![seed];
        let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
        let mut n = 0;
        while let Some(i) = todo.pop() {
            if hits[i] == 0 {
                continue;
            }
            n += hits[i];
            hits[i] = 0;
            let (x, y) = (i % cols, i / cols);
            x0 = x0.min(x * cell);
            y0 = y0.min(y * cell);
            x1 = x1.max((x + 1) * cell);
            y1 = y1.max((y + 1) * cell);
            for j in y.saturating_sub(1)..=(y + 1).min(rows - 1) {
                for i in x.saturating_sub(1)..=(x + 1).min(cols - 1) {
                    if hits[j * cols + i] > 0 {
                        todo.push(j * cols + i);
                    }
                }
            }
        }
        let (bw, bh) = (x1 - x0, y1 - y0);
        if n >= 3 * d * d
            && bw >= w / 22
            && bw <= w / 4
            && bh >= 2 * cell
            && bh < h / 7
            && bw >= 2 * bh
            && x0 > d
            && y0 > 2 * d
            && x1 + d < w
        {
            out.push((n, (x0, y0, x1, y1)));
        }
    }
    out.sort_unstable_by_key(|v| std::cmp::Reverse(v.0));
    out.into_iter().take(3).map(|(_, b)| b).collect()
}

type Shift = (isize, isize);
type Sample = (usize, usize);
fn features(f: &Frame, (l, t, r, b): Rect) -> Vec<Sample> {
    let d = radius(f);
    let mut out = vec![];
    for y in (t..b).step_by(2) {
        for x in (l..r).step_by(2) {
            let p = y * f.w + x;
            let (a, b) = (ridge(&f.y, p, d), ridge(&f.y, p, f.w * d));
            if (10..=40).contains(&a.max(b)) {
                out.push((p, if a > b { d } else { d * f.w }));
            }
        }
    }
    let step = out.len().div_ceil(192).max(1);
    out.into_iter().step_by(step).collect()
}
fn align(f: &Frame, points: &[Sample], rect: Rect, (x, y): Shift) -> Option<Shift> {
    let d = radius(f) as isize;
    let (l, t, r, b) = rect;
    let mut best = 4 * points.len() as i32;
    let mut found = None;
    for dy in y - d..=y + d {
        if t as isize + dy < d || b as isize + dy + d > f.h as isize {
            continue;
        }
        for dx in x - d..=x + d {
            if l as isize + dx < d || r as isize + dx + d > f.w as isize {
                continue;
            }
            let off = dy * f.w as isize + dx;
            let score = points
                .iter()
                .map(|&(i, s)| ridge(&f.y, (i as isize + off) as usize, s).clamp(-15, 20))
                .sum::<i32>();
            if score > best {
                best = score;
                found = Some((dx, dy));
            }
        }
    }
    found
}
fn trace(data: &[Frame], seed: usize, rect: Rect, points: &[Sample]) -> Vec<(usize, Shift)> {
    let mut path = vec![];
    for backward in [false, true] {
        let mut start = (0, 0);
        let seq = if backward { 0..seed } else { seed..data.len() };
        for i in seq {
            let k = if backward { seed - 1 - i } else { i };
            if let Some(pos) = align(&data[k], points, rect, start) {
                path.push((k, pos));
                start = pos;
            }
        }
    }
    path.sort_unstable();
    path
}

// One bit per bright or dark chroma extremum, per channel. A passing
// match in a flat grey patch must never authorize a repair by itself.
fn colour(f: &Frame, x: usize, y: usize) -> u8 {
    let step = (radius(f) + 1) & !1;
    if x < step || x + step >= f.w || y < step || y + step >= f.h {
        return 0;
    }
    let mut bits = 0;
    for ch in 0..2 {
        let p = y / 2 * f.w + (x & !1) + ch;
        let high = ridge(&f.uv, p, step).max(ridge(&f.uv, p, step / 2 * f.w));
        let low = valley(&f.uv, p, step).max(valley(&f.uv, p, step / 2 * f.w));
        bits |= u8::from((2..=18).contains(&high)) << (2 * ch);
        bits |= u8::from((2..=18).contains(&low)) << (2 * ch + 1);
    }
    bits
}

#[derive(Clone)]
struct Colour {
    samples: Vec<(usize, usize, u8)>,
}
impl Colour {
    fn present(&self, f: &Frame, (dx, dy): Shift) -> bool {
        let hits = self
            .samples
            .iter()
            .filter(|&&(x, y, expected)| {
                let x = x.saturating_add_signed(dx);
                let y = y.saturating_add_signed(dy);
                colour(f, x, y) & expected != 0
            })
            .count();
        8 * hits >= self.samples.len()
    }
}

fn footprint(
    data: &[Frame],
    (l, t, r, b): Rect,
    path: &[(usize, Shift)],
) -> Option<(Vec<usize>, Colour)> {
    let (w, h) = (data[0].w, data[0].h);
    let d = radius(&data[0]);
    let (x0, y0, x1, y1) = (
        l.saturating_sub(2 * d),
        t.saturating_sub(15 * d),
        (r + 2 * d).min(w),
        (b + 3 * d).min(h),
    );
    if path.iter().any(|&(_, (x, y))| {
        x0 as isize + x < (d + 2) as isize
            || y0 as isize + y < (d + 2) as isize
            || x1 as isize + x + (d + 2) as isize >= w as isize
            || y1 as isize + y + (d + 2) as isize >= h as isize
    }) {
        return None;
    }
    let mut samples = vec![];
    let mut out = vec![];
    let mut count = [0; 5];
    for y in (y0..y1).step_by(2) {
        for x in (x0..x1).step_by(2) {
            let mut agree = [0; 5];
            for &(k, (dx, dy)) in path {
                let f = &data[k];
                let (px, py) = ((x as isize + dx) as usize, (y as isize + dy) as usize);
                let p = py * w + px;
                let luma = [d, d * w, (w - 1) * d, (w + 1) * d]
                    .into_iter()
                    .map(|s| ridge(&f.y, p, s))
                    .max()
                    .unwrap_or_default();
                agree[0] += usize::from((6..=42).contains(&luma));
                let bits = colour(f, px, py);
                for (ch, n) in agree[1..].iter_mut().enumerate() {
                    *n += usize::from(bits & (1 << ch) != 0);
                }
            }
            let stable = agree.map(|n| 3 * n >= path.len());
            for (i, ok) in stable.into_iter().enumerate() {
                count[i] += usize::from(ok);
            }
            let bits = stable[1..]
                .iter()
                .enumerate()
                .fold(0u8, |mask, (ch, &ok)| mask | (u8::from(ok) << ch));
            if bits != 0 {
                samples.push((x, y, bits));
            }
            if bits != 0 || stable[0] {
                out.push(y * w + x);
            }
        }
    }

    if count[0] < d * d * 3 || *count[1..].iter().max()? < d * d * 2 {
        return None;
    }
    let step = samples.len().div_ceil(128).max(1);
    let marks = Colour {
        samples: samples.into_iter().step_by(step).collect(),
    };
    Some((out, marks))
}
fn valley(a: &[u8], p: usize, d: usize) -> i32 {
    i32::from(a[p - d].min(a[p + d])) - i32::from(a[p])
}

#[derive(Clone)]
pub(super) struct Track {
    first: usize,
    path: Vec<(f64, Shift)>,
    rect: Rect,
    probes: Vec<Sample>,
    ink: Patch,
    marks: Colour,
}

// Even a perfect trajectory is not enough. Require visible background
// variation through the moving ink, and independent, co-moving colour.
fn translucent(data: &[Frame], path: &[(usize, Shift)], points: &[Sample]) -> usize {
    let w = data[0].w;
    points
        .iter()
        .filter(|&&(p, step)| {
            let mut pattern = drift::Blend::default();
            for &(i, (x, y)) in path {
                let p = (p as isize + y * w as isize + x) as usize;
                let luma = &data[i].y;
                pattern.record(
                    (f64::from(luma[p - step]) + f64::from(luma[p + step])) / 2.,
                    f64::from(luma[p]),
                );
            }
            pattern.follows_background()
        })
        .count()
}

fn shifted((l, t, r, b): Rect, (dx, dy): Shift, (w, h): (usize, usize)) -> Option<Rect> {
    let (l, t, r, b) = (
        l.checked_add_signed(dx)?,
        t.checked_add_signed(dy)?,
        r.checked_add_signed(dx)?,
        b.checked_add_signed(dy)?,
    );
    (l >= 4 && t >= 4 && r + 4 <= w && b + 4 <= h).then_some((l, t, r, b))
}

// Never touch a legible clock or an unredacted insert. Check the actual
// frame even if it falls between two valid observations.
fn smooth(f: &Frame, (l, t, r, b): Rect) -> bool {
    for y in t - 2..b + 2 {
        for x in l - 2..r + 2 {
            let i = y * f.w + x;
            let v = f.y[i];
            if v.abs_diff(f.y[i - 2]).max(v.abs_diff(f.y[i - 2 * f.w])) > 46 {
                return false;
            }
        }
    }
    for y in t / 2 - 1..b.div_ceil(2) + 1 {
        for x in l - 2..r + 2 {
            let i = y * f.w + x;
            let c = f.uv[i];
            if c.abs_diff(f.uv[i - 2]).max(c.abs_diff(f.uv[i - f.w])) > 28 {
                return false;
            }
        }
    }
    true
}

impl Track {
    pub(super) fn fit(data: &[Frame], duration: f64, regions: &mut Vec<Region>) -> Option<Self> {
        if duration < 3.0 || data.len() < 16 || data[0].h < 360 {
            return None;
        }
        let seed = data.len() / 2;
        for rect in candidates(&data[seed]) {
            if let Some(fitted) = Self::follow(data, duration, seed, rect, regions) {
                return Some(fitted);
            }
        }
        None
    }
    fn follow(
        data: &[Frame],
        duration: f64,
        seed: usize,
        rect: Rect,
        regions: &mut Vec<Region>,
    ) -> Option<Self> {
        let (w, h) = (data[0].w, data[0].h);
        let probes = features(&data[seed], rect);
        if probes.len() < 40 {
            return None;
        }
        let path = trace(data, seed, rect, &probes);
        if path.len() * 5 < data.len() * 4 {
            return None;
        }
        let moved = path.windows(2).filter(|p| p[0].1 != p[1].1).count();
        if 3 * moved < path.len() * 2
            || !path
                .iter()
                .any(|(_, (x, y))| x.unsigned_abs() >= w / 60 || y.unsigned_abs() >= h / 35)
        {
            return None;
        }
        let observed = translucent(data, &path, &probes);

        if 2 * observed < probes.len() {
            return None;
        }
        let (pixels, marks) = footprint(data, rect, &path)?;
        let d = radius(&data[seed]).div_ceil(2);
        let points = patch::expand(&pixels, (w, h), d, d + 1);
        let ink = Patch::new((w, h), &points)?;
        let (l, t, r, b) = ink.rect;
        let area = (r - l) * (b - t);

        if t >= h / 6 || points.len() * 4 > area * 3 || b - t > h / 5 {
            return None;
        }
        let step = duration / data.len() as f64;
        let mut positions = vec![];
        for (k, delta) in path {
            let bounds = shifted(ink.rect, delta, (w, h))?;
            if smooth(&data[k], bounds) && marks.present(&data[k], delta) {
                positions.push((data[k].pts.seconds(), delta));
            }
        }

        if positions.len() * 4 < data.len() * 3 {
            return None;
        }
        let first = regions.len();
        for (i, &(_, delta)) in positions.iter().enumerate() {
            regions.push(Region {
                kind: "moving_logo",
                method: "strokes",
                bounds: shifted(ink.rect, delta, (w, h))?,
                span: drift::span(&positions, i, step, duration),
                guide: None,
            });
        }
        Some(Self {
            first,
            path: positions,
            rect,
            probes,
            ink,
            marks,
        })
    }
    pub(super) fn apply(
        &mut self,
        f: &mut Frame,
        regions: &[Region],
        policy: &mut Option<&mut crate::Repair>,
    ) -> Result<(), String> {
        let t = f.pts.seconds();
        let (_, _, k) = drift::nearest(&self.path, t);
        let estimate = self.path[k].1;
        let index = self.first + k;
        let [a, b] = regions[index].span;
        if t < a || t >= b || policy.as_ref().is_some_and(|p| !p.automatic(index, t)) {
            return Ok(());
        }
        let Some((x, y)) = align(f, &self.probes, self.rect, estimate) else {
            return Ok(());
        };
        let shift = (x & !1, y & !1);
        let Some(rect) = shifted(self.ink.rect, shift, (f.w, f.h)) else {
            return Ok(());
        };
        if self.marks.present(f, (x, y)) && smooth(f, rect) {
            self.ink.apply_at(f, shift)?;
            if let Some(p) = policy {
                p.applied(index);
            }
        }
        Ok(())
    }
}
