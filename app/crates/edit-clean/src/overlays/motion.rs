//! A solid, nearly square plate can hide every pixel of a moving edge. Align
//! nearby views using only the visible ring around it. Prefer surfaces seen
//! repeatedly, connected to matching pixels on that ring. A missing observation
//! stays a spatial estimate. Never transfer a whole patch from one other frame.
//!
//! Work on a fixed grid so CPU and memory are bounded even at 4K. This pass
//! is reserved for a single dense plate with no other detected overlays. Its
//! result is always flagged for visual review.

use crate::{mask::Rect, Frame};
use std::sync::Arc;

// The interior is 92 by 92 samples, with one known sample on each side.
const R: i32 = 46;
const N: usize = 2 * R as usize + 2;
const CENTER: i32 = R + 1;
const EXTENT: i32 = R * 5;
const WIDTH: usize = 2 * EXTENT as usize;
// Every third grid point is enough for a distance to the nearest matching edge.
const SIDE: usize = 33;
const LIMIT: f32 = 24.;
const HORIZON: f64 = 1.35;
const STEP_LIMIT: f32 = 20.;
const MAX_GAP: f64 = 0.36;

#[derive(Clone, Copy, Default)]
struct Pixel(u8, u8, u8);

impl Pixel {
    fn distance(self, p: Self) -> i32 {
        i32::from(self.0.abs_diff(p.0)) * 2
            + i32::from(self.1.abs_diff(p.1))
            + i32::from(self.2.abs_diff(p.2))
    }
    fn color(self) -> [f32; 3] {
        [self.0 as f32, self.1 as f32, self.2 as f32]
    }
}

pub(super) struct View {
    pub(super) at: f64,
    pixels: Vec<Option<Pixel>>,
}

type Point = (i32, i32, Pixel);
impl View {
    pub fn new(f: &Frame, (l, t, r, b): Rect) -> Self {
        let axis = |start: usize, end: usize, limit: usize| {
            let step = (end - start) as f32 / (2 * R) as f32;
            (-EXTENT..EXTENT)
                .map(|i| {
                    let p = (start as f32 + (i as f32 + R as f32 + 0.5) * step).floor() as i32;
                    (p >= 0 && p + 1 < limit as i32).then_some(p as usize)
                })
                .collect::<Vec<_>>()
        };
        let xs = axis(l, r, f.w);
        let ys = axis(t, b, f.h);
        let mut pixels = vec![None; WIDTH * WIDTH];
        for (iy, y) in ys.into_iter().enumerate() {
            let Some(y) = y.filter(|y| *y >= f.h / 6) else {
                continue;
            };
            for (ix, &x) in xs.iter().enumerate() {
                let Some(x) = x else { continue };
                if x + 1 >= l && x < r && y + 1 >= t && y < b {
                    continue;
                }
                let p = y * f.w + x;
                let c = y / 2 * f.w + (x & !1);
                let value = [p, p + 1, p + f.w, p + f.w + 1]
                    .iter()
                    .map(|&i| u16::from(f.y[i]))
                    .sum::<u16>();
                pixels[iy * WIDTH + ix] = Some(Pixel((value / 4) as u8, f.uv[c], f.uv[c + 1]));
            }
        }
        Self {
            at: f.pts.seconds(),
            pixels,
        }
    }

    fn get(&self, x: i32, y: i32) -> Option<Pixel> {
        let (x, y) = ((x + EXTENT) as usize, (y + EXTENT) as usize);
        if x >= WIDTH || y >= WIDTH {
            return None;
        }
        self.pixels[y * WIDTH + x]
    }

    fn ring(&self, step: usize) -> Vec<Point> {
        let mut points = Vec::new();
        for y in (-104..=104).step_by(step) {
            for x in (-104..=104).step_by(step) {
                if let Some(p) = self.get(x, y) {
                    points.push((x, y, p));
                }
            }
        }
        points
    }
}

#[derive(Clone, Copy, Default)]
struct Link {
    warp: Warp,
    error: f32,
}

impl Link {
    fn between(a: &View, b: &View) -> Self {
        Warp::fit(&a.ring(14), &a.ring(6), b)
    }

    // Check both directions. A pair of unrelated frames can have similar
    // colours, but tracking there and back should also return to the start.
    fn extend(self, step: Self, reverse: Self) -> Option<Self> {
        let error = self.error.max(step.error);
        let residual = step.warp.then(reverse.warp).0;
        if error >= STEP_LIMIT || residual[0].abs().max(residual[1].abs()) > 14 {
            return None;
        }
        Some(Self {
            warp: self.warp.then(step.warp),
            error,
        })
    }
}

#[derive(Clone, Copy, Default)]
struct Warp([i32; 6]);
impl Warp {
    // Affine displacement in grid units, with the linear terms in 64ths.
    fn at(self, x: i32, y: i32) -> (i32, i32) {
        let [a, b, c, d, e, f] = self.0;
        (
            x + a + ((c * x + d * y + 32) >> 6),
            y + b + ((e * x + f * y + 32) >> 6),
        )
    }
    // Evaluate the composed map at the origin and at both basis vectors.
    // Bound scale and shear so small fit errors cannot grow without limit.
    fn then(self, next: Self) -> Self {
        let map = |x, y| {
            let (a, b) = self.at(x, y);
            next.at(a, b)
        };
        let (x, y) = map(0, 0);
        let (i, j) = map(64, 0);
        let (u, v) = map(0, 64);
        Self([
            x,
            y,
            (i - x - 64).clamp(-15, 20),
            (u - x).clamp(-16, 16),
            (j - y).clamp(-16, 16),
            (v - y - 64).clamp(-15, 20),
        ])
    }

    fn error(self, view: &View, ring: &[Point], best: f32) -> f32 {
        let mut n = 0;
        let mut cost = 0;
        // Even a perfect match on all remaining points cannot beat this
        // bound. Check it once per block outside the inner loop.
        let cap = (best * ring.len() as f32).ceil() as i32;
        for block in ring.chunks(24) {
            for &(x, y, p) in block {
                let (i, j) = self.at(x, y);
                if let Some(q) = view.get(i, j) {
                    n += 1;
                    cost += p.distance(q).min(65);
                }
            }
            if cost > cap {
                return f32::INFINITY;
            }
        }
        if n * 2 < ring.len() || n < 12 {
            return f32::INFINITY;
        }
        let distortion = self.0[2..].iter().map(|v| v.abs()).sum::<i32>() as f32;
        cost as f32 / n as f32 + 0.024 * distortion + 7. * (1. - n as f32 / ring.len() as f32)
    }
    fn fit(coarse: &[Point], fine: &[Point], view: &View) -> Link {
        let mut warp = Self::default();
        let mut best = warp.error(view, coarse, f32::INFINITY);
        for y in (-152..=152).step_by(8) {
            for x in (-152..=152).step_by(8) {
                let candidate = Self([x, y, 0, 0, 0, 0]);
                let error = candidate.error(view, coarse, best);
                if error < best {
                    best = error;
                    warp = candidate;
                }
            }
        }
        best = warp.error(view, fine, f32::INFINITY);
        for step in [5, 3, 2, 1] {
            for _ in 0..3 {
                let init = best;
                for k in 0..6 {
                    let p = warp;
                    for offset in [-step, step] {
                        let mut next = p;
                        next.0[k] += offset;
                        let [_, _, a, b, c, d] = next.0;
                        if a.abs().max(d.abs()) > 13 || b.abs().max(c.abs()) > 20 {
                            continue;
                        }
                        let error = next.error(view, fine, best);
                        if error < best {
                            best = error;
                            warp = next;
                        }
                    }
                }
                if init == best {
                    break;
                }
            }
        }
        Link { warp, error: best }
    }
}

// Local parallax can move a silhouette relative to its background even
// when a single affine warp correctly registers the camera. Match patches
// on the visible perimeter and extend only their small residual shifts.
const C: usize = 7;
#[derive(Clone, Copy)]
struct Drift {
    offset: [(i16, i16); C * C],
}
impl Drift {
    fn fit(warp: Warp, target: &View, view: &View) -> Self {
        let mut result = Self {
            offset: [(0, 0); C * C],
        };
        for (i, offset) in result.offset.iter_mut().enumerate() {
            let (u, v) = (i % C, i / C);
            if u.min(v).min(C - 1 - u).min(C - 1 - v) > 0 {
                continue;
            }
            let x = u as i32 * 16 - 48;
            let y = v as i32 * 16 - 48;
            let mut patch = Vec::with_capacity(81);
            for b in (-16..=16).step_by(4) {
                for a in (-16..=16).step_by(4) {
                    if let Some(p) = target.get(x + a, y + b) {
                        let (j, k) = warp.at(x + a, y + b);
                        patch.push((j, k, p));
                    }
                }
            }
            if patch.len() < 14 {
                continue;
            }
            let cost = |dx: i32, dy: i32| {
                let mut total = 0;
                let mut n = 0;
                for &(x, y, p) in &patch {
                    if let Some(q) = view.get(x + dx, y + dy) {
                        total += p.distance(q).min(48);
                        n += 1;
                    }
                }
                if n * 3 < patch.len() * 2 {
                    return 1e5;
                }
                total as f32 / n as f32
                    + (dx * dx + dy * dy) as f32 * 0.034
                    + (1. - n as f32 / patch.len() as f32) * 12.
            };
            let mut best = cost(0, 0);
            if best < 4. {
                continue;
            }
            let mut choice = (0, 0);
            for step in [6, 3, 1] {
                let (a, b) = choice;
                let extent = if step == 6 { 2 } else { 1 };
                for y in -extent..=extent {
                    for x in -extent..=extent {
                        let p = (a + x * step, b + y * step);
                        let error = cost(p.0, p.1);
                        if error < best {
                            best = error;
                            choice = p;
                        }
                    }
                }
            }
            if best < 26. {
                *offset = ((choice.0 * 8) as i16, (choice.1 * 8) as i16);
            }
        }
        for _ in 0..6 {
            for y in 1..C - 1 {
                for x in 1..C - 1 {
                    let i = y * C + x;
                    let mut sum = (0, 0);
                    for j in [i - 1, i + 1, i - C, i + C] {
                        sum.0 += result.offset[j].0;
                        sum.1 += result.offset[j].1;
                    }
                    result.offset[i] = (sum.0 / 4, sum.1 / 4);
                }
            }
        }
        result
    }
    #[inline]
    fn at(&self, warp: Warp, x: i32, y: i32) -> (i32, i32) {
        let (t, u) = (
            (x + 48).clamp(0, 95) as usize,
            (y + 48).clamp(0, 95) as usize,
        );
        let i = u / 16 * C + t / 16;
        let (a, b) = ((t % 16) as i32, (u % 16) as i32);
        let p = warp.at(x, y);
        let [d, e, f, g] = [i, i + 1, i + C, i + C + 1].map(|j| self.offset[j]);
        let delta = |d: i16, e: i16, f: i16, g: i16| {
            (((d as i32 * (16 - a) + e as i32 * a) * (16 - b)
                + (f as i32 * (16 - a) + g as i32 * a) * b)
                + 1024)
                >> 11
        };
        (
            p.0 + delta(d.0, e.0, f.0, g.0),
            p.1 + delta(d.1, e.1, f.1, g.1),
        )
    }
}
struct Match<'a> {
    drift: Drift,
    view: &'a View,
    warp: Warp,
    weight: f32,
    distance: Vec<f32>,
}

impl<'a> Match<'a> {
    fn new(target: &View, view: &'a View, warp: Warp, weight: f32) -> Self {
        let mut candidate = Self {
            drift: Drift::fit(warp, target, view),
            view,
            warp,
            weight,
            distance: vec![110.; SIDE * SIDE],
        };
        candidate.support(target);
        candidate
    }

    // Propagate evidence in from visible, agreeing edges. Crossing an
    // unobserved boundary costs more than walking along one surface.
    fn support(&mut self, target: &View) {
        let mut colors = [None; SIDE * SIDE];
        for (i, c) in colors.iter_mut().enumerate() {
            let x = (i % SIDE) as i32 * 3 - 48;
            let y = (i / SIDE) as i32 * 3 - 48;
            let (a, b) = self.drift.at(self.warp, x, y);
            *c = self.view.get(a, b);
            if let (Some(p), Some(q)) = (*c, target.get(x, y)) {
                self.distance[i] = p.distance(q).min(80) as f32;
            }
        }
        for _ in 0..2 {
            for forward in [true, false] {
                for j in 0..colors.len() {
                    let i = if forward { j } else { colors.len() - 1 - j };
                    let Some(p) = colors[i] else {
                        continue;
                    };
                    for d in [1, SIDE] {
                        let k = if forward { i.wrapping_sub(d) } else { i + d };
                        if k >= colors.len() || (d == 1 && i / SIDE != k / SIDE) {
                            continue;
                        }
                        if let Some(q) = colors[k] {
                            let cost = 0.52 + (p.distance(q) as f32 * 0.22).min(22.);
                            self.distance[i] = self.distance[i].min(self.distance[k] + cost);
                        }
                    }
                }
            }
        }
    }

    fn sample(&self, x: i32, y: i32, base: Pixel) -> Option<(Pixel, f32)> {
        let (a, b) = self.drift.at(self.warp, x, y);
        let p = self.view.get(a, b)?;
        let (u, v) = ((x + 48) as usize, (y + 48) as usize);
        let i = v / 3 * SIDE + u / 3;
        let interp = |i: usize| {
            self.distance[i] + (self.distance[i + 1] - self.distance[i]) * (u % 3) as f32 / 3.
        };
        let a0 = interp(i);
        let err = a0 + (interp(i + SIDE) - a0) * (v % 3) as f32 / 3.;
        let local = (2. - err / 42.).clamp(0., 1.);
        let visible = ((a.abs().max(b.abs()) - R + 1) as f32 / 8.).clamp(0., 1.);
        let similar = (1.5 - p.0.abs_diff(base.0) as f32 / 112.).clamp(0.05, 1.);
        let weight = self.weight * local * visible * similar;
        (weight > 0.).then_some((p, weight))
    }
}

fn add(sum: &mut [f32; 3], color: [f32; 3], weight: f32) {
    for (a, b) in sum.iter_mut().zip(color) {
        *a += b * weight;
    }
}

#[derive(Clone, Copy, Default)]
struct Anchor {
    color: [f32; 3],
    weight: f32,
}

fn consensus(votes: &[(Pixel, f32)], base: Pixel, depth: usize) -> Anchor {
    let mut best = 0f32;
    let mut total = 0.;
    let mut value = [0.; 3];
    for &(p, w) in votes {
        let support = votes
            .iter()
            .map(|&(q, a)| {
                let d = p.distance(q) as f32 / 31.;
                a / (1. + d * d)
            })
            .sum::<f32>();
        let weight = w * support * support;
        add(&mut value, p.color(), weight);
        total += weight;
        best = best.max(support * (support - w + 0.05).sqrt());
    }
    if total < 0.001 {
        return Anchor::default();
    }
    let color = value.map(|v| v / total);
    let close = (1. - (color[0] - base.0 as f32).abs() / 55.).clamp(0., 1.);
    let edge = close + (1. - close) * (depth as f32 / 17.).min(1.);
    Anchor {
        color,
        weight: (best * 2. * edge).min(0.96),
    }
}

// Solve the remaining unobserved interior against the actual frame border.
// Shorten the stencil at the edge of the mask and reduce diffusion across
// strong intensity changes. Reuse the coarse solution at each finer scale.
fn interpolate(anchors: &[Anchor], colors: &mut [[f32; 3]]) {
    for step in [16, 8, 4, 2, 1] {
        for _ in 0..if step >= 8 { 10 } else { 5 } {
            for y in 1..N - 1 {
                for x in 1..N - 1 {
                    let p = y * N + x;
                    let mut sum = [0.; 3];
                    let mut total = 0.;
                    for (direction, distance) in [
                        (-1isize, x),
                        (1, N - 1 - x),
                        (-(N as isize), y),
                        (N as isize, N - 1 - y),
                    ] {
                        let length = distance.min(step);
                        let other = colors[p.wrapping_add_signed(direction * length as isize)];
                        let d = (colors[p][0] - other[0]).abs();
                        let scale = 16. + step as f32;
                        let weight = step as f32 / length as f32 * scale / (scale + d);
                        add(&mut sum, other, weight);
                        total += weight;
                    }
                    let gain = (anchors[p].weight * 1.6).min(0.82);
                    let mut result = sum.map(|v| v * (1. - gain) / total);
                    add(&mut result, anchors[p].color, gain);
                    colors[p] = result;
                }
            }
        }
    }
}

#[derive(Clone)]
pub(super) struct Motion {
    pub rect: Rect,
    views: Arc<[View]>,
    links: Arc<[[Link; 2]]>,
}

impl Motion {
    pub fn new(shot: &[Frame], rect: Rect) -> Self {
        let views: Arc<[View]> = shot.iter().map(|f| View::new(f, rect)).collect();
        let links = views
            .windows(2)
            .map(|p| [Link::between(&p[0], &p[1]), Link::between(&p[1], &p[0])])
            .collect();
        Self { rect, views, links }
    }

    // A large displacement can align the road while losing a walking person's
    // legs. Also try registering through successive views, so each step only
    // needs to track a small change. Stop at a cut or a gap in the samples.
    fn paths(&self, target: &View, coarse: &[Point], fine: &[Point]) -> Vec<Option<Link>> {
        let mut paths = vec![None; self.views.len()];
        let delta = |v: &View| (target.at - v.at).abs();
        let Some((start, nearest)) = self
            .views
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| delta(a).total_cmp(&delta(b)))
        else {
            return paths;
        };
        if delta(nearest) > MAX_GAP {
            return paths;
        }
        let first = if delta(nearest) < 0.018 {
            Link::default()
        } else {
            Warp::fit(coarse, fine, nearest)
        };
        for direction in [-1isize, 1] {
            let mut i = start;
            let mut path = first;
            while let Some(j) = i
                .checked_add_signed(direction)
                .filter(|&j| j < self.views.len())
            {
                let gap = (self.views[i].at - self.views[j].at).abs();
                if gap > MAX_GAP || delta(&self.views[j]) > HORIZON {
                    break;
                }
                let [forward, backward] = self.links[i.min(j)];
                let next = if j < i {
                    path.extend(backward, forward)
                } else {
                    path.extend(forward, backward)
                };
                let Some(next) = next else {
                    break;
                };
                paths[j] = Some(next);
                path = next;
                i = j;
            }
        }
        paths
    }

    pub fn apply(
        &self,
        f: &mut Frame,
        nearby: &[Arc<View>],
        covered: impl Fn(usize, usize) -> bool,
    ) {
        let (l, t, r, b) = self.rect;
        let (w, h) = (r - l, b - t);
        let at = f.pts.seconds();
        let fallback;
        let target = if let Some(view) = nearby.iter().find(|p| p.at == at) {
            view.as_ref()
        } else {
            fallback = View::new(f, self.rect);
            &fallback
        };
        let coarse = target.ring(14);
        let fine = target.ring(6);
        let mut matches = Vec::new();
        let mut best = f32::INFINITY;
        // The sparse samples still help when the camera moves very little.
        // Never count an observation twice or vote with the target itself.
        let paths = self.paths(target, &coarse, &fine);
        let extra = self
            .views
            .iter()
            .zip(paths)
            .filter(|(v, _)| !nearby.iter().any(|p| (p.at - v.at).abs() < 0.018));
        for (view, path) in nearby.iter().map(|v| (v.as_ref(), None)).chain(extra) {
            let delta = (target.at - view.at).abs();
            if !(0.016..=HORIZON).contains(&delta) {
                continue;
            }
            let Link { warp, error } = Warp::fit(&coarse, &fine, view);
            best = best.min(error);
            let weight = 1. / (1. + 1.35 * delta as f32);
            let direct = (error < LIMIT && warp.0 != [0; 6])
                .then(|| Match::new(target, view, warp, weight * ((LIMIT - error) / 8.).min(1.)));
            // Only a substantial displacement can uncover the middle of
            // the plate. For short movements prefer the direct fit.
            let via = path
                .filter(|p| delta > 0.21 && p.warp.0[0].abs().max(p.warp.0[1].abs()) >= 10)
                .map(|p| {
                    Match::new(
                        target,
                        view,
                        p.warp,
                        weight * ((22. - p.error) / 9.).min(1.),
                    )
                });
            if direct.is_some() || via.is_some() {
                matches.push([direct, via]);
            }
        }
        let confidence = ((22. - best) * 0.2).clamp(0., 1.);
        let mut colors = vec![[0.; 3]; N * N];
        let mut anchors = vec![Anchor::default(); N * N];
        let mut votes = Vec::with_capacity(matches.len());
        let index = |i: usize, a: usize, b: usize| match i {
            0 => a - 2,
            i if i == N - 1 => b,
            _ => a + ((2 * i - 1) * (b - a) / (2 * (N - 2))),
        };
        for y in 0..N {
            for x in 0..N {
                let i = y * N + x;
                let (u, v) = (index(x, l, r), index(y, t, b));
                let c = v / 2 * f.w + (u & !1);
                let base = Pixel(f.y[v * f.w + u], f.uv[c], f.uv[c + 1]);
                colors[i] = base.color();
                let depth = x.min(N - 1 - x).min(y.min(N - 1 - y));
                if depth == 0 || confidence == 0. {
                    continue;
                }
                votes.clear();
                // Each observation still casts just one vote, even if it
                // had two plausible alignments. Select by local support.
                for pair in &matches {
                    if let Some(vote) = pair
                        .iter()
                        .flatten()
                        .filter_map(|m| m.sample(x as i32 - CENTER, y as i32 - CENTER, base))
                        .max_by(|a, b| a.1.total_cmp(&b.1))
                    {
                        votes.push(vote);
                    }
                }
                let mut a = consensus(&votes, base, depth);
                a.weight *= confidence * (depth as f32 / 10.).min(1.);
                // Unsupported structure must fade into the interpolation
                // from this frame, especially at a fast-moving occlusion.
                let prior =
                    (1. - a.weight).max(0.) * 0.004 + (1. - depth as f32 / 10.).max(0.) * 0.085;
                let mix = a.weight / (a.weight + prior);
                a.color = a.color.map(|v| v * mix);
                add(&mut a.color, base.color(), 1. - mix);
                a.weight += prior;
                anchors[i] = a;
            }
        }
        interpolate(&anchors, &mut colors);
        let coord = |x: usize, size: usize| {
            let v = (x as f32 + 0.5) * (N - 2) as f32 / size as f32 + 0.5;
            (v as usize, v.fract())
        };
        for y in t..b {
            let (j, dy) = coord(y - t, h);
            for x in l..r {
                if !covered(x, y) {
                    continue;
                }
                let (i, dx) = coord(x - l, w);
                let p = j * N + i;
                let sample = |k: usize| {
                    let row = |p: usize| colors[p][k] * (1. - dx) + colors[p + 1][k] * dx;
                    (row(p) * (1. - dy) + row(p + N) * dy + 0.5) as u8
                };
                f.y[y * f.w + x] = sample(0);
                if y.is_multiple_of(2) && x.is_multiple_of(2) {
                    let c = y / 2 * f.w + x;
                    f.uv[c] = sample(1);
                    f.uv[c + 1] = sample(2);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shift(x: i32, error: f32) -> Link {
        Link {
            warp: Warp([x, 0, 0, 0, 0, 0]),
            error,
        }
    }

    #[test]
    fn paths_accumulate_camera_motion_in_both_directions_but_stop_at_gaps_and_cuts() {
        let views = [0., 0.5, 0.66, 0.83, 1., 1.16, 1.33, 1.5]
            .into_iter()
            .map(|at| View {
                at,
                pixels: Vec::new(),
            })
            .collect();
        let mut links = vec![[shift(24, 4.), shift(-24, 3.)]; 7];
        links[4][0].error = 8.;
        links[5][0].error = f32::INFINITY;
        let motion = Motion {
            rect: (0, 0, 92, 92),
            views,
            links: links.into(),
        };
        let paths = motion.paths(&motion.views[3], &[], &[]);
        assert_eq!(
            paths
                .iter()
                .map(|v| v.map(|p| p.warp.at(0, 0).0))
                .collect::<Vec<_>>(),
            [
                None,
                Some(-48),
                Some(-24),
                None,
                Some(24),
                Some(48),
                None,
                None
            ]
        );
        assert_eq!(paths[5].unwrap().error, 8.);
        // Two unrelated views can have a convincing one-way match.
        assert!(shift(24, 5.).extend(shift(30, 4.), shift(12, 3.)).is_none());
    }

    #[test]
    fn translation_before_a_small_pan_and_zoom_changes_the_new_origin() {
        let start = shift(48, 3.).warp;
        let step = Warp([4, -5, 8, 0, 0, 8]);
        let composed = start.then(step);
        for (x, y) in [(0, 0), (64, 0), (0, 64), (-24, 16)] {
            let (u, v) = start.at(x, y);
            assert_eq!(composed.at(x, y), step.at(u, v));
        }
    }
}
