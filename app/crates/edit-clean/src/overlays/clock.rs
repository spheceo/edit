//! Camera markings can sit below a subtitle. Reserve the header regardless
//! of confidence. Near the bottom corners require repeated neutral white
//! strokes with dark edges. Only protect the pixels visible in this frame:
//! never invent a digit occluded by publisher text.

use super::patch::{self, Patch};
use crate::{mask::Rect, Frame};

fn ink(f: &Frame, p: usize) -> bool {
    let c = p / f.w / 2 * f.w + ((p % f.w) & !1);
    f.y[p] > 160 && f.uv[c].abs_diff(128) < 25 && f.uv[c + 1].abs_diff(128) < 25
}

fn stable(shot: &[Frame], (l, t, r, b): Rect) -> Vec<usize> {
    let (w, h) = (shot[0].w, shot[0].h);
    let step = shot.len().div_ceil(16);
    let n = shot.len().div_ceil(step);
    let d = (h / 240).max(2);
    let mut out = Vec::new();
    for y in t.max(d)..b.min(h - d) {
        for x in l.max(d)..r.min(w - d) {
            let p = y * w + x;
            let mut count = 0;
            for f in shot.iter().step_by(step) {
                if ink(f, p)
                    && (t > h / 2 || f.y[p] > 198)
                    && [p - d, p + d, p - d * w, p + d * w]
                        .iter()
                        .any(|&q| f.y[p].saturating_sub(f.y[q]) > 65)
                {
                    count += 1;
                }
            }
            if 2 * count >= n {
                out.push(p);
            }
        }
    }
    out
}

// Compact persistent corner strips get no automatic logo repair. The
// publisher bugs we remove can be much larger, even in the same corner.
pub(super) fn protected((l, t, r, b): Rect, (w, h): (usize, usize)) -> bool {
    t < h / 6
        || (b > h * 96 / 100
            && b - t <= h / 12
            && r - l > 2 * (b - t)
            && (r < w * 2 / 5 || l > w * 3 / 5))
}

#[derive(Clone, Default)]
pub(super) struct Camera {
    header: Vec<u8>,
    bottom: Vec<Rect>,
    pub top: Option<Patch>,
    anchors: Vec<usize>,
}

// Count registered bright strokes beside darker pixels. A bright sky or a
// blurred transition should not match merely because the row got brighter.
fn hits(f: &Frame, anchors: &[usize]) -> usize {
    let d = (f.h / 240).max(2);
    anchors
        .iter()
        .filter(|&&p| {
            ink(f, p)
                && [p - d, p + d, p - d * f.w, p + d * f.w]
                    .iter()
                    .any(|&q| f.y[p].saturating_sub(f.y[q]) > 45)
        })
        .count()
}

// AXON places a unit ID below the date. Other cameras put the ID beside
// the time. Separate those fields before looking for changing digits.
fn timestamp(shot: &[Frame]) -> Option<Vec<usize>> {
    let (w, h) = (shot[0].w, shot[0].h);
    let points = stable(shot, (w / 2, 0, w, h / 7));
    let mut rows = vec![0; h / 7];
    for &i in &points {
        rows[i / w] += 1;
    }
    // A flare behind the clock can join both lines or add a few dense
    // pixels above them. Measure the line against its own peak.
    let threshold = (w / 90).max(4).max(*rows.iter().max()? / 4);
    let mut start = 0;
    let height = loop {
        start += rows.get(start..)?.iter().position(|&n| n >= threshold)?;
        let h1 = rows[start..]
            .iter()
            .take_while(|&&n| n >= threshold)
            .count();
        if h1 >= (h / 90).max(4) {
            if h1 > h / 18 {
                return None;
            }
            break h1;
        }
        start += h1;
    };
    let mut strokes = points
        .into_iter()
        .filter(|p| (start..start + height).contains(&(p / w)))
        .collect::<Vec<_>>();
    let (l, _, r, _) = patch::bounds(&strokes, w)?;
    if r - l < w / 8 || strokes.len() < w / 2 {
        return None;
    }
    // A device number is a long, separate field. A shorter UTC offset
    // after a normal space belongs to the time. Split independently of
    // motion because the unit itself can change during a cut.
    let mut columns = vec![false; w];
    for &p in &strokes {
        columns[p % w] = true;
    }
    let mut prev = l;
    for (x, &marked) in columns.iter().enumerate().take(r).skip(l + 1) {
        if !marked {
            continue;
        }
        let gap = x - prev;
        if prev - l >= w / 8
            && (2 * gap >= 3 * height || (5 * gap >= 4 * height && r - x >= 6 * height))
        {
            strokes.retain(|p| p % w < x);
            break;
        }
        prev = x;
    }
    // A missing or partially obscured banner must not count as all the
    // digits ticking at once, or turn static text into a working clock.
    let visible: Vec<_> = shot
        .iter()
        .filter(|f| 5 * hits(f, &strokes) >= 4 * strokes.len())
        .collect();
    if visible.len() < 2 {
        return None;
    }
    let changed = strokes
        .iter()
        .filter(|&&p| visible.iter().any(|f| f.y[p] < 110))
        .count();
    (changed >= height && changed * 3 < strokes.len()).then_some(strokes)
}

impl Camera {
    // Repeated edges in a short shot can join a changing caption to
    // the stationary camera readout. Classifying the union as a publisher
    // logo would hide half the line from the subtitle detector.
    pub fn includes_readout(&self, (x, y, r, b): Rect) -> bool {
        r - x >= 4 * (b - y)
            && self.bottom.iter().any(|&(l, t, right, foot)| {
                2 * right.min(r).saturating_sub(l.max(x)) >= right - l
                    && 2 * foot.min(b).saturating_sub(t.max(y)) >= foot - t
            })
    }

    pub fn clear_bottom(&self) -> bool {
        self.bottom.is_empty()
    }
    pub fn find(shot: &[Frame], remove_timestamp: bool) -> Self {
        let (w, h) = (shot[0].w, shot[0].h);
        let mut camera = Self::default();
        let pad = (h / 270).max(2);
        for (l, r) in [(0, w / 3), (w * 2 / 3, w)] {
            let points = stable(shot, (l, h * 94 / 100, r, h - pad));
            if let Some(bounds) = patch::bounds(&points, w) {
                if points.len() > w / 5 && bounds.2 - bounds.0 > w / 12 {
                    camera.bottom.push(patch::pad(bounds, pad, (w, h)));
                }
            }
        }
        if remove_timestamp {
            camera.top = timestamp(shot).and_then(|mut points| {
                let (l, t, r, b) = patch::bounds(&points, w)?;
                camera.anchors.clone_from(&points);
                // Include all positions taken by changing seconds. Keep the
                // vertical limits on the first line and skip coloured emblems.
                for y in t..b {
                    for x in l..r {
                        let p = y * w + x;
                        if shot
                            .iter()
                            .step_by(shot.len().div_ceil(24))
                            .any(|f| ink(f, p))
                        {
                            points.push(p);
                        }
                    }
                }
                let mask = patch::expand(&points, (w, h), pad + 1, pad + 1);
                Patch::new((w, h), &mask)
            });
        }
        camera
    }
    pub fn save(&mut self, f: &Frame) -> Vec<(usize, u8, [u8; 2])> {
        // The feather around an otherwise valid guide can cross into the
        // header. Restore both planes before any explicit timestamp repair.
        let n = f.h.div_ceil(12) * f.w;
        self.header.clear();
        self.header.extend_from_slice(&f.y[..2 * n]);
        self.header.extend_from_slice(&f.uv[..n]);
        let mut out = vec![];
        for &(l, t, r, b) in &self.bottom {
            for y in t..b {
                for x in l..r {
                    let p = y * f.w + x;
                    if ink(f, p)
                        || (x > 0 && ink(f, p - 1))
                        || (x + 1 < f.w && ink(f, p + 1))
                        || (y > 0 && ink(f, p - f.w))
                        || (y + 1 < f.h && ink(f, p + f.w))
                    {
                        let c = (y / 2) * f.w + (x & !1);
                        out.push((p, f.y[p], [f.uv[c], f.uv[c + 1]]));
                    }
                }
            }
        }
        out
    }
    pub fn restore(
        &mut self,
        f: &mut Frame,
        points: &[(usize, u8, [u8; 2])],
        explicit: Option<&mut crate::Repair>,
    ) -> Result<bool, String> {
        let n = self.header.len() / 3;
        f.y[..2 * n].copy_from_slice(&self.header[..2 * n]);
        f.uv[..n].copy_from_slice(&self.header[2 * n..]);
        if let Some(repair) = explicit {
            // A manually drawn fill can target the upper left. Guard the
            // camera clock and ID even if the box's feather overlaps them.
            if repair.has_explicit() {
                repair.explicit(f)?;
                let left = (f.w / 2) & !1;
                for (plane, saved) in [
                    (&mut f.y[..2 * n], &self.header[..2 * n]),
                    (&mut f.uv[..n], &self.header[2 * n..]),
                ] {
                    for (row, before) in plane.chunks_exact_mut(f.w).zip(saved.chunks_exact(f.w)) {
                        row[left..].copy_from_slice(&before[left..]);
                    }
                }
            }
        }
        for &(p, y, c) in points {
            f.y[p] = y;
            let i = (p / f.w / 2) * f.w + ((p % f.w) & !1);
            f.uv[i..i + 2].copy_from_slice(&c);
        }
        if let Some(top) = &mut self.top {
            if 3 * hits(f, &self.anchors) >= self.anchors.len() {
                top.apply(f)?;
                return Ok(true);
            }
        }
        Ok(false)
    }
}
