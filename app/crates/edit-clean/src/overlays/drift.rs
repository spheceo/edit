//! A translucent publisher mark can drift across the picture. Look for a
//! compact constellation of the same stroke corners translating together
//! over changing backgrounds. A moving object is not sufficient: require
//! the fitted inverse blend to remove the aligned detail, and re-register
//! on each emitted frame. Never fill the rectangle swept out by the mark.

use super::{clock, Region};
use crate::{mask::Rect, Frame, TrackedMark};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Clone)]
pub(super) struct Track {
    first: usize,
    path: Vec<(f64, Rect)>,
    mark: Arc<TrackedMark>,
}

#[derive(Ord, PartialOrd, PartialEq, Eq, Clone, Copy)]
struct Corner {
    orientation: u8,
    x: i32,
    y: i32,
}

// A physical sign can follow the same trajectory as an added mark. For a
// translucent stroke its brightness must vary *with* the adjacent scene,
// with a slope below one. A rigid printed corner or solid lettering fails.
#[derive(Clone, Default)]
pub(super) struct Blend {
    n: usize,
    sum: [f64; 5],
}

impl Blend {
    fn observe(&mut self, frame: &Frame, corner: Corner) {
        let i = corner.y as usize * frame.w + corner.x as usize;
        let scene = (f64::from(frame.y[i - 1].min(frame.y[i + 1]))
            + f64::from(frame.y[i - frame.w].min(frame.y[i + frame.w])))
            / 2.;
        let ink = f64::from(frame.y[i]);
        self.record(scene, ink);
    }
    pub(super) fn record(&mut self, scene: f64, ink: f64) {
        self.n += 1;
        for (sum, x) in self
            .sum
            .iter_mut()
            .zip([scene, ink, scene * scene, scene * ink, ink * ink])
        {
            *sum += x;
        }
    }
    // A faint coloured overlay on an already soft field may be added
    // with a screen blend. Its brightness still follows the background.
    pub(super) fn follows_background(&self) -> bool {
        let n = self.n as f64;
        let [x, y, xx, xy, yy] = self.sum;
        let (scene, cov, ink) = (n * xx - x * x, n * xy - x * y, n * yy - y * y);
        scene > 49. * n * n
            && cov > 0.60 * scene
            && cov < 1.50 * scene
            && cov * cov > 0.80 * scene * ink
            && (6. * n..=36. * n).contains(&(y - x))
    }
    fn translucent(&self) -> bool {
        let n = self.n as f64;
        let [x, y, xx, xy, yy] = self.sum;
        let (scene, cov, ink) = (n * xx - x * x, n * xy - x * y, n * yy - y * y);
        scene > 81. * n * n
            && cov > 0.1 * scene
            && cov < 0.96 * scene
            && cov * cov > 0.55 * scene * ink
    }
}

// Keep right angles in bright strokes. Along both arms the outside must
// stay consistently darker than the inside. Quantize only the two edge
// directions: the scene can change right through a translucent letter.
fn corners(f: &Frame, regions: &[Region]) -> Vec<Corner> {
    let (w, h) = (f.w, f.h);
    let arm = (h / 180 + 1).clamp(3, 7);
    let mut points = vec![];
    for y in (h / 6).max(arm)..(h - arm).min(h * 94 / 100) {
        for x in arm..w - arm {
            let p = y * w + x;
            let v = f.y[p];
            let side = f.y[p - 1].min(f.y[p + 1]).max(f.y[p - w].min(f.y[p + w]));
            if !(80..=237).contains(&v) || v.saturating_sub(side) < 8 {
                continue;
            }
            if regions.iter().any(|r| {
                let (l, t, right, b) = r.bounds;
                x >= l && x < right && y >= t && y < b
            }) {
                continue;
            }
            let dx = if f.y[p - 1] < f.y[p + 1] { 1isize } else { -1 };
            let dy = if f.y[p - w] < f.y[p + w] {
                w as isize
            } else {
                -(w as isize)
            };
            let line = |inside: isize, edge: isize| {
                let mut sum = 0;
                for i in 0..arm {
                    let q = p as isize + i as isize * inside;
                    let a = f.y[q as usize];
                    let contrast = a.saturating_sub(f.y[(q - edge) as usize]);
                    if contrast < 8 || a.abs_diff(v) > 35 {
                        return false;
                    }
                    sum += usize::from(contrast);
                }
                (14 * arm..=110 * arm).contains(&sum)
            };
            if line(dx, dy) && line(dy, dx) {
                points.push(Corner {
                    orientation: u8::from(dx > 0) * 2 + u8::from(dy > 0),
                    x: x as i32,
                    y: y as i32,
                });
                // Bounding the number of features also bounds pairwise voting.
                if points.len() > 800 {
                    return vec![];
                }
            }
        }
    }
    points.sort_unstable();
    points
}

// Vote for a single pixel translation, ignoring the stationary objects.
// Sorted points and votes give deterministic tie-breaking.
fn shift(a: &[Corner], b: &[Corner]) -> Option<(usize, i32, i32)> {
    let mut votes = vec![];
    for c in a {
        let first = b.partition_point(|p| p.orientation < c.orientation);
        let last = b.partition_point(|p| p.orientation <= c.orientation);
        for p in &b[first..last] {
            if p.x != c.x || p.y != c.y {
                votes.push((p.x - c.x, p.y - c.y));
            }
        }
    }
    votes.sort_unstable();
    votes
        .chunk_by(|a, b| a == b)
        .map(|v| (v.len(), v[0].0, v[0].1))
        .max()
        .filter(|&(n, _, _)| n >= 5)
}

type Path = Vec<(f64, i32, i32)>;

// A corner need not survive every background. Collect evidence in the
// moving coordinate system, then use only repeated corners to register
// the path again. This rejects a second, stronger peak from camera motion.
fn trace(shot: &[Frame], regions: &[Region]) -> Option<(Vec<Corner>, Path)> {
    let (w, h) = (shot[0].w, shot[0].h);
    let far =
        |x: i32, y: i32| x.unsigned_abs() as usize > w / 32 || y.unsigned_abs() as usize > h / 32;
    let mut points = vec![None; shot.len()];
    let pivots = [1, 3, 5, 7].map(|j| j * shot.len() / 8);
    for i in pivots {
        points[i] = Some(corners(&shot[i], regions));
    }
    let mut support = [[0; 4]; 4];
    for (i, &a) in pivots.iter().enumerate() {
        for (j, &b) in pivots[..i].iter().enumerate() {
            if let Some((n, x, y)) = shift(points[a].as_deref()?, points[b].as_deref()?) {
                if far(x, y) {
                    support[i][j] = n;
                    support[j][i] = n;
                }
            }
        }
    }
    // Require strong agreement with at least two other distant frames
    // before paying to scan the rest of the shot.
    let (second, _, seed) = support
        .into_iter()
        .zip(pivots)
        .map(|(mut votes, i)| {
            votes.sort_unstable();
            (votes[2], votes[3], i)
        })
        .max()?;
    if second < 8 {
        return None;
    }
    for (i, p) in points.iter_mut().enumerate() {
        p.get_or_insert_with(|| corners(&shot[i], regions));
    }
    let anchor = points[seed].as_deref()?;
    let mut observations = BTreeMap::<Corner, Blend>::new();
    let mut count = 0;
    for (i, (f, item)) in shot.iter().zip(&points).enumerate() {
        if i == seed {
            continue;
        }
        let other = item.as_ref()?;
        if let Some((_, dx, dy)) = shift(anchor, other) {
            if !far(dx, dy) {
                continue;
            }
            count += 1;
            for &c in other {
                let relative = Corner {
                    x: c.x - dx,
                    y: c.y - dy,
                    ..c
                };
                observations.entry(relative).or_default().observe(f, c);
            }
        }
    }
    if count < 10 {
        return None;
    }
    let mut repeated = vec![];
    let mut translucent = 0;
    for (corner, blend) in observations {
        if blend.n >= 5 && blend.n * 5 >= count {
            translucent += usize::from(blend.translucent());
            repeated.push(corner);
        }
    }
    if repeated.len() < 8 || translucent < 5 || translucent * 4 < repeated.len() {
        return None;
    }
    let mut path = vec![];
    for (i, (f, other)) in shot.iter().zip(points).enumerate() {
        if i == seed {
            path.push((f.pts.seconds(), 0, 0));
        } else if let Some((_, x, y)) = shift(&repeated, &other?) {
            path.push((f.pts.seconds(), x, y));
        }
    }
    // If one vote locks onto the background, let the two adjacent
    // measurements predict the search centre. The current frame must
    // still correlate with the measured strokes before anything changes.
    let initial = path.clone();
    for (i, triplet) in initial.windows(3).enumerate() {
        let (from, x, y) = triplet[0];
        let (to, r, b) = triplet[2];
        let (time, a, c) = triplet[1];
        if to > from && (r.abs_diff(x) as usize) < w / 11 && (b.abs_diff(y) as usize) < h / 8 {
            let u = (time - from) / (to - from);
            let predict = |p: i32, q: i32| (p as f64 + u * (q - p) as f64).round() as i32;
            let (px, py) = (predict(x, r), predict(y, b));
            if a.abs_diff(a.clamp(x.min(r), x.max(r))) as usize > w / 45
                || c.abs_diff(c.clamp(y.min(b), y.max(b))) as usize > h / 35
            {
                path[i + 1] = (time, px, py);
            }
        }
    }
    (path.len() * 3 >= shot.len() * 2).then_some((repeated, path))
}

// Cap each observation at one sample interval so an interrupted track
// cannot claim the missing frames. At a midpoint the later sample wins.
pub(super) fn span<T>(path: &[(f64, T)], i: usize, step: f64, duration: f64) -> [f64; 2] {
    let time = path[i].0;
    let start = if i == 0 {
        0.
    } else {
        (path[i - 1].0 + time) * 0.5
    };
    let end = path.get(i + 1).map_or(duration, |p| (time + p.0) * 0.5);
    [start.max(time - step), end.min(time + step)]
}

pub(super) fn nearest<T>(path: &[(f64, T)], time: f64) -> (usize, usize, usize) {
    // Both trackers require at least twelve observations.
    let b = path
        .partition_point(|p| p.0 < time)
        .clamp(1, path.len() - 1);
    let a = b - 1;
    let nearest = if time - path[a].0 < path[b].0 - time {
        a
    } else {
        b
    };
    (a, b, nearest)
}

impl Track {
    pub(super) fn fit(shot: &[Frame], duration: f64, regions: &mut Vec<Region>) -> Option<Self> {
        if shot.len() < 16 || duration < 2.5 {
            return None;
        }
        let (w, h) = (shot[0].w, shot[0].h);
        let (repeated, path) = trace(shot, regions)?;
        let (mut l, mut t, mut r, mut b) = (w as i32, h as i32, 0, 0);
        for c in repeated {
            l = l.min(c.x);
            t = t.min(c.y);
            r = r.max(c.x);
            b = b.max(c.y);
        }
        if r - l < (w / 20) as i32
            || b - t < (h / 35) as i32
            || r - l > (w / 3) as i32
            || b - t > (h / 4) as i32
        {
            return None;
        }
        let (mut left, mut top, mut right, mut bottom) = (0, 0, 0, 0);
        let mut travel = 0;
        let mut positions = vec![];
        let pad = (h / 28).max(5) as i32;
        let horizontal = pad * 2;
        for &(time, x, y) in &path {
            if l + x < horizontal
                || t + y < pad
                || r + x + horizontal >= w as i32
                || b + y + pad >= h as i32
            {
                continue;
            }
            let rect = (
                (l + x - horizontal) as usize,
                (t + y - pad) as usize,
                (r + x + horizontal) as usize,
                (b + y + pad) as usize,
            );
            if clock::protected(rect, (w, h)) {
                continue;
            }
            left = left.min(x);
            top = top.min(y);
            right = right.max(x);
            bottom = bottom.max(y);
            if positions
                .last()
                .is_some_and(|(_, last): &(f64, Rect)| last.0 != rect.0 || last.1 != rect.1)
            {
                travel += 1;
            }
            positions.push((time, rect));
        }
        if positions.len() < 12
            || 2 * travel < positions.len()
            || ((right - left) < (w / 10) as i32 && (bottom - top) < (h / 10) as i32)
        {
            return None;
        }
        let step = duration / shot.len() as f64;
        let boxes = positions
            .iter()
            .map(|&(time, rect)| (time - step * 0.49, time + step * 0.49, rect))
            .collect::<Vec<_>>();
        let mark = TrackedMark::fit_strokes(shot, &boxes)?;
        if !mark.confident {
            return None;
        }
        let first = regions.len();
        for (i, &(_, rect)) in positions.iter().enumerate() {
            regions.push(Region {
                kind: "moving_logo",
                method: "inverse-blend",
                guide: None,
                bounds: rect,
                span: span(&positions, i, step, duration),
            });
        }
        Some(Self {
            first,
            path: positions,
            mark: Arc::new(mark),
        })
    }

    pub(super) fn apply(
        &self,
        f: &mut Frame,
        regions: &[Region],
        policy: &mut Option<&mut crate::Repair>,
    ) {
        let t = f.pts.seconds();
        let (a, b, n) = nearest(&self.path, t);
        let idx = self.first + n;
        let [start, end] = regions[idx].span;
        if t < start || t >= end || policy.as_ref().is_some_and(|p| !p.automatic(idx, t)) {
            return;
        }
        let mut rect = self.path[n].1;
        let (from, p) = self.path[a];
        let (to, q) = self.path[b];
        if p.0.abs_diff(q.0) < f.w / 12 && p.1.abs_diff(q.1) < f.h / 8 && to > from {
            // Include the half sample before the first position and after
            // the last one. Keep the search box the same size at the edges.
            let u = ((t - from) / (to - from)).clamp(-0.75, 1.75);
            let blend = |a: usize, b: usize| (a as f64 * (1. - u) + b as f64 * u).round() as usize;
            let (x, y) = (blend(p.0, q.0), blend(p.1, q.1));
            rect = (x, y, x + p.2 - p.0, y + p.3 - p.1);
            if rect.2 > f.w || rect.3 > f.h || clock::protected(rect, (f.w, f.h)) {
                return;
            }
        }
        if self.mark.apply_strokes(f, rect) {
            if let Some(p) = policy {
                p.applied(idx);
            }
        }
    }
}
