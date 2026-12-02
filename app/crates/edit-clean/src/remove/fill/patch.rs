//! Filling a hole with patches of real texture from around it (Criminisi, Pérez and
//! Toyama, 2004).
//!
//! Repeatedly: of the pixels on the hole's edge, take the one whose surroundings are most
//! known and where a strong edge (like a chair's outline) runs into the hole; find the 9x9
//! patch around the hole most like what's known around that pixel; copy its pixels into the
//! unknown part. Edges carry on into the hole instead of blurring, and texture stays texture.
//! Every pixel it writes comes from the same frame, just from somewhere nearby.

use super::Fill;
use crate::mask::Rect;
use crate::Frame;

/// Patches are (2R + 1) pixels square.
const R: usize = 4;
/// Room around the box to take patches from.
const PAD: usize = 20;
/// Patches are only taken from this far to either side, so they come from the same object.
const SIDEWAYS: usize = 48;
/// Tie-breaker per squared pixel of distance: nearer texture wins.
const DISTANCE_COST: f32 = 0.1;

/// Fill the `todo` pixels of `fill` (box `rect`, box-local) with patches. Only pixels outside
/// `hole` are used as patches; `hole` pixels not in `todo` already have a fill, and count as
/// known.
pub(crate) fn patch(
    f: &Frame,
    (x0, y0, x1, y1): Rect,
    hole: &[bool],
    todo: &[bool],
    fill: &mut Fill,
) {
    let (w, sw) = (f.w, x1 - x0);
    let cw = sw / 2;
    // Work in the box plus room around it, all three planes at full size.
    let (ex0, ey0) = (x0.saturating_sub(PAD) & !1, y0.saturating_sub(PAD) & !1);
    let (ex1, ey1) = (((x1 + PAD + 1) & !1).min(w), ((y1 + PAD + 1) & !1).min(f.h));
    let (ew, eh) = (ex1 - ex0, ey1 - ey0);
    let n = ew * eh;
    let (mut img, mut known, mut source, mut confidence) = (
        vec![[0.0f32; 3]; n],
        vec![true; n],
        vec![true; n],
        vec![1.0f32; n],
    );
    for ei in 0..n {
        let (px, py) = (ex0 + ei % ew, ey0 + ei / ew);
        let c = (py / 2) * w + px / 2 * 2;
        img[ei] = [f.y[py * w + px] as f32, f.uv[c] as f32, f.uv[c + 1] as f32];
        if (x0..x1).contains(&px) && (y0..y1).contains(&py) {
            let k = (py - y0) * sw + px - x0;
            if hole[k] {
                source[ei] = false;
                if todo[k] {
                    (known[ei], confidence[ei]) = (false, 0.0);
                } else {
                    let kc = ((py - y0) / 2) * cw + (px - x0) / 2;
                    img[ei] = [fill.y[k], fill.u[kc], fill.v[kc]];
                }
            }
        }
    }

    // Patch centres whose whole patch is real scene.
    let inside = |c: usize, len: usize| c >= R && c + R < len;
    let is_source: Vec<bool> = (0..n)
        .map(|ei| (ei % ew, ei / ew))
        .map(|(x, y)| {
            inside(x, ew)
                && inside(y, eh)
                && (y - R..=y + R).all(|yy| (x - R..=x + R).all(|xx| source[yy * ew + xx]))
        })
        .collect();
    let Some(first) = is_source
        .iter()
        .position(|&s| s)
        .map(|ei| (ei % ew, ei / ew))
    else {
        return;
    };

    let mut left = known.iter().filter(|&&k| !k).count();
    // Rows and columns (inclusive) holding every unknown pixel: only there can the next one be.
    let mut unknown = (0..n)
        .filter(|&ei| !known[ei])
        .fold((ew, eh, 0, 0), |(a, b, c, d), ei| {
            (
                a.min(ei % ew),
                b.min(ei / ew),
                c.max(ei % ew),
                d.max(ei / ew),
            )
        });
    for _ in 0..left + 10 {
        if left == 0 {
            break;
        }
        // The edge pixel to fill next: how much of its patch is known (confidence) times how
        // strongly an edge runs into the hole there (data).
        let mut best: Option<(usize, usize, f32)> = None;
        let mut best_priority = -1.0f32;
        let (ux0, uy0, ux1, uy1) = unknown;
        unknown = (ew, eh, 0, 0);
        for ly in uy0.max(R)..(uy1 + 1).min(eh.saturating_sub(R)) {
            for lx in ux0.max(R)..(ux1 + 1).min(ew.saturating_sub(R)) {
                let ei = ly * ew + lx;
                if known[ei] {
                    continue;
                }
                unknown = (
                    unknown.0.min(lx),
                    unknown.1.min(ly),
                    unknown.2.max(lx),
                    unknown.3.max(ly),
                );
                if !(known[ei - 1] || known[ei + 1] || known[ei - ew] || known[ei + ew]) {
                    continue;
                }
                let (mut sum, mut edge, mut strength) = (0.0f32, (0.0f32, 0.0f32), 0.0f32);
                for yy in ly - R..=ly + R {
                    for xx in lx - R..=lx + R {
                        let j = yy * ew + xx;
                        if !known[j] {
                            continue;
                        }
                        sum += confidence[j];
                        if xx > 0
                            && xx + 1 < ew
                            && yy > 0
                            && yy + 1 < eh
                            && known[j - 1]
                            && known[j + 1]
                            && known[j - ew]
                            && known[j + ew]
                        {
                            let (gx, gy) = (
                                (img[j + 1][0] - img[j - 1][0]) * 0.5,
                                (img[j + ew][0] - img[j - ew][0]) * 0.5,
                            );
                            if gx * gx + gy * gy > strength {
                                (strength, edge) = (gx * gx + gy * gy, (gx, gy));
                            }
                        }
                    }
                }
                let c = sum / ((2 * R + 1) * (2 * R + 1)) as f32;
                // The hole's edge direction, and the strongest edge across it.
                let (nx, ny) = (
                    (known[ei + 1] as i32 - known[ei - 1] as i32) as f32,
                    (known[ei + ew] as i32 - known[ei - ew] as i32) as f32,
                );
                let data = ((-edge.1 * nx + edge.0 * ny).abs()
                    / (nx * nx + ny * ny).sqrt().max(1.0)
                    / 255.0)
                    .max(0.001);
                if c * data > best_priority {
                    (best_priority, best) = (c * data, Some((lx, ly, c)));
                }
            }
        }
        let Some((px, py, c)) = best else { break };

        // The source patch most like what's known around it.
        let (mut from, mut lowest) = (first, f32::INFINITY);
        let candidates = (0..eh).flat_map(|sy| {
            (px.saturating_sub(SIDEWAYS)..(px + SIDEWAYS + 1).min(ew)).map(move |sx| (sx, sy))
        });
        for (sx, sy) in candidates.filter(|&(sx, sy)| is_source[sy * ew + sx]) {
            let mut ssd = 0.0f32;
            'rows: for d in 0..(2 * R + 1) * (2 * R + 1) {
                let (dx, dy) = (d % (2 * R + 1), d / (2 * R + 1));
                let pi = (py + dy - R) * ew + px + dx - R;
                if known[pi] {
                    let (a, b) = (img[pi], img[(sy + dy - R) * ew + sx + dx - R]);
                    ssd += (a[0] - b[0]).powi(2)
                        + 0.5 * ((a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2));
                    if ssd >= lowest {
                        break 'rows;
                    }
                }
            }
            let cost = ssd
                + DISTANCE_COST
                    * ((sx as f32 - px as f32).powi(2) + (sy as f32 - py as f32).powi(2));
            if cost < lowest {
                (lowest, from) = (cost, (sx, sy));
            }
        }

        for d in 0..(2 * R + 1) * (2 * R + 1) {
            let (dx, dy) = (d % (2 * R + 1), d / (2 * R + 1));
            let pi = (py + dy - R) * ew + px + dx - R;
            if !known[pi] {
                img[pi] = img[(from.1 + dy - R) * ew + from.0 + dx - R];
                (known[pi], confidence[pi]) = (true, c);
                left -= 1;
            }
        }
    }

    for k in (0..sw * (y1 - y0)).filter(|&k| todo[k]) {
        let (lx, ly) = (k % sw, k / sw);
        let v = img[(y0 + ly - ey0) * ew + x0 + lx - ex0];
        fill.y[k] = v[0];
        if lx % 2 == 0 && ly % 2 == 0 {
            let kc = (ly / 2) * cw + lx / 2;
            (fill.u[kc], fill.v[kc]) = (v[1], v[2]);
        }
    }
}
