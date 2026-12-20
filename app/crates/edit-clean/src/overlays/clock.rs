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
}

// AXON prints the date and time above its device ID. Split the rows before
// growing the mask. Require both a wide line of close-set white strokes and
// some changing digits, so a stationary device label alone isn't a clock.
fn timestamp(shot: &[Frame]) -> Option<Vec<usize>> {
    let (w, h) = (shot[0].w, shot[0].h);
    let points = stable(shot, (w / 2, 0, w, h / 7));
    let mut rows = vec![0; h / 7];
    for &i in &points {
        rows[i / w] += 1;
    }
    let dense = |&n: &usize| n >= (w / 90).max(4);
    let start = rows.iter().position(dense)?;
    let height = rows[start..].iter().take_while(|&n| dense(n)).count();
    if height < (h / 90).max(4) || height > h / 18 {
        return None;
    }
    let mut strokes = points
        .into_iter()
        .filter(|p| (start..start + height).contains(&(p / w)))
        .collect::<Vec<_>>();
    let (l, _, r, _) = patch::bounds(&strokes, w)?;
    if r - l < w / 8 || strokes.len() < w / 2 {
        return None;
    }
    let mut changed = 0;
    let mut last_digit = l;
    let mut columns = vec![false; w];
    for &p in &strokes {
        columns[p % w] = true;
        if shot.iter().any(|f| f.y[p] < 110) {
            changed += 1;
            last_digit = last_digit.max(p % w);
        }
    }
    // Some cameras place the unit ID beside the clock on one banner.
    // Stop at the wide field separator after the ticking seconds. A
    // regular space before a timezone belongs to the timestamp.
    let mut prev = last_digit;
    for (x, &ink) in columns.iter().enumerate().take(r).skip(last_digit + 1) {
        if !ink {
            continue;
        }
        if (x - prev) * 2 >= height * 3 {
            strokes.retain(|p| p % w < x);
            break;
        }
        prev = x;
    }
    (changed >= height && changed * 3 < strokes.len()).then_some(strokes)
}

impl Camera {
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
    pub fn save(&mut self, f: &Frame) -> Vec<(usize, u8, u8)> {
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
                    if ink(f, p) || [p - 1, p + 1, p - f.w, p + f.w].iter().any(|&q| ink(f, q)) {
                        out.push((p, f.y[p], f.uv[(y / 2) * f.w + x]));
                    }
                }
            }
        }
        out
    }
    pub fn restore(&mut self, f: &mut Frame, points: &[(usize, u8, u8)]) -> Result<(), String> {
        let n = self.header.len() / 3;
        f.y[..2 * n].copy_from_slice(&self.header[..2 * n]);
        f.uv[..n].copy_from_slice(&self.header[2 * n..]);
        for &(p, y, c) in points {
            f.y[p] = y;
            f.uv[(p / f.w / 2) * f.w + p % f.w] = c;
        }
        if let Some(top) = &mut self.top {
            top.apply(f)?;
        }
        Ok(())
    }
}
