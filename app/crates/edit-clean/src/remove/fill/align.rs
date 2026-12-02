//! Lining views up with the scene now.
//!
//! Between a view and now, things move: a chair rocks, an arm shifts. So the hole is cut into
//! narrow vertical strips, and for each strip every small shift of each view (the one before
//! and the one after) is scored by how well the shifted view matches the real pixels just above
//! and below the hole. Choosing each strip on its own would jitter, so the choice runs across
//! the strips together (Viterbi): neighbours prefer similar shifts, but may jump where one
//! object ends and another begins, like a wall beside a chair. The winner is then refined to
//! the pixel, top and bottom separately (for things that lean), and to the half pixel.
//!
//! Each strip also keeps its misfit (after taking out any overall change in brightness): where
//! even the best shift doesn't match, what's behind the hole has changed in a way no shift
//! explains, and the strip is left to `patch`.

use super::{Fill, View};
use crate::mask::Rect;
use crate::Frame;

/// Strips are this many pixels apart.
pub(crate) const STRIP: usize = 8;
/// Rows compared above and below the hole.
const BORDER: usize = 14;
/// Largest shift tried, across and up/down, and the step between shifts tried at first.
const DX_MAX: isize = 24;
const DY_MAX: isize = 10;
const GRID: isize = 2;
/// How far around a box a view must reach for any shift to land inside it.
pub(crate) const REACH: usize = BORDER + DX_MAX as usize + 2;
/// Misfit (mean luma difference, brightness change taken out) above which a strip is patched.
const MISFIT: f32 = 24.0;

/// Scoring a shift: its size, the view's age, keeping last frame's choice, and (between
/// neighbouring strips) a cost per grid step of difference, capped so a jump stays possible,
/// plus a cost for switching between the before and after view.
const SHIFT_COST: f32 = 0.08;
const AGE_COST: f32 = 0.02;
const STEADY_BONUS: f32 = 0.5;
const STEP_COST: f32 = 1.5;
const JUMP_COST: f32 = 6.0;
const SWITCH_COST: f32 = 1.5;
/// Refining top and bottom on their own: cost per pixel away from the strip's shift, and per
/// half pixel.
const LEAN_COST: f32 = 0.25;
const HALF_COST: f32 = 0.05;

/// Pixels (x, y) along a strip's border, above or below the hole.
type Border = Vec<(usize, usize)>;

/// One strip's choice: which view (`src`, 0 = before, 1 = after), its shift, the refined
/// shifts at the top and bottom of the hole, and how badly even that fits.
#[derive(Clone, Copy)]
pub(crate) struct Shift {
    src: usize,
    dx: isize,
    dy: isize,
    top: (f32, f32),
    bottom: (f32, f32),
    misfit: f32,
}

/// The fill for box `rect` from `views` aligned to frame `f` around `hole` (box-local mask),
/// and which hole pixels no view fits (for `patch`). `steady` holds each strip's choice from
/// the previous frame (indexed by x / `STRIP`), and is updated.
pub(crate) fn align(
    f: &Frame,
    views: [&View; 2],
    rect: Rect,
    hole: &[bool],
    steady: &mut [Option<Shift>],
) -> (Fill, Vec<bool>) {
    let (x0, y0, x1, y1) = rect;
    let (sw, sh) = (x1 - x0, y1 - y0);
    // The hole's top and bottom in each column, and its left and right ends.
    let (mut top, mut bottom, mut left, mut right) = (vec![sh; sw], vec![0; sw], sw, 0);
    for k in (0..sw * sh).filter(|&k| hole[k]) {
        let (x, y) = (k % sw, k / sw);
        (top[x], bottom[x], left, right) =
            (top[x].min(y), bottom[x].max(y), left.min(x), right.max(x));
    }
    let mut centres: Vec<usize> = (x0 + left + STRIP / 2..=x0 + right)
        .step_by(STRIP)
        .collect();
    if centres.is_empty() {
        centres.push(x0 + (left + right) / 2);
    }
    let shifts = choose(f, views, rect, hole, &top, &bottom, &centres, steady);
    for (&cx, &s) in centres.iter().zip(&shifts) {
        if let Some(slot) = steady.get_mut(cx / STRIP) {
            *slot = Some(s);
        }
    }

    // Every pixel of the box takes its shift from the strips on either side: blended between
    // them where they agree, the nearer one's where they don't (an object's edge). Down a
    // column, the shift goes from the top's to the bottom's.
    let (cw, ch) = (sw / 2, sh / 2);
    let mut fill = Fill {
        y: vec![0.0; sw * sh],
        u: vec![128.0; cw * ch],
        v: vec![128.0; cw * ch],
    };
    let mut misfit = vec![false; sw * sh];
    for lx in 0..sw {
        let gx = x0 + lx;
        let (a, b, s) = neighbours(&centres, &shifts, gx);
        let agree = a.src == b.src && (a.dx - b.dx).abs() <= 2 && (a.dy - b.dy).abs() <= 2;
        let near = if s >= 0.5 { b } else { a };
        let err = if agree {
            a.misfit * (1.0 - s) + b.misfit * s
        } else {
            near.misfit
        };
        let (yt, yb) = if top[lx] <= bottom[lx] {
            (top[lx] as f32, bottom[lx] as f32)
        } else {
            (0.0, (sh - 1) as f32)
        };
        for ly in 0..sh {
            let k = ly * sw + lx;
            misfit[k] = hole[k] && err > MISFIT;
            let t = ((ly as f32 - yt) / (yb - yt).max(1.0)).clamp(0.0, 1.0);
            let lean = |s: Shift| {
                (
                    s.top.0 * (1.0 - t) + s.bottom.0 * t,
                    s.top.1 * (1.0 - t) + s.bottom.1 * t,
                )
            };
            let (src, (dx, dy)) = if agree {
                let ((ax, ay), (bx, by)) = (lean(a), lean(b));
                (a.src, (ax * (1.0 - s) + bx * s, ay * (1.0 - s) + by * s))
            } else {
                (near.src, lean(near))
            };
            let (sx, sy) = (gx as f32 + dx, (y0 + ly) as f32 + dy);
            fill.y[k] = views[src].sample_y(sx, sy);
            if lx % 2 == 0 && ly % 2 == 0 {
                let kc = (ly / 2) * cw + lx / 2;
                fill.u[kc] = views[src].sample_uv(sx, sy, 0);
                fill.v[kc] = views[src].sample_uv(sx, sy, 1);
            }
        }
    }
    (fill, misfit)
}

/// The strips on either side of column `gx`, and how far it is from the first to the second.
fn neighbours(centres: &[usize], shifts: &[Shift], gx: usize) -> (Shift, Shift, f32) {
    let last = centres.len() - 1;
    if gx <= centres[0] {
        return (shifts[0], shifts[0], 0.0);
    }
    if gx >= centres[last] {
        return (shifts[last], shifts[last], 0.0);
    }
    let i = centres.partition_point(|&c| c < gx);
    let (c0, c1) = (centres[i - 1], centres[i]);
    (
        shifts[i - 1],
        shifts[i],
        (gx - c0) as f32 / (c1 - c0).max(1) as f32,
    )
}

/// Choose each strip's view and shift (Viterbi across strips), then refine.
#[allow(clippy::too_many_arguments)]
fn choose(
    f: &Frame,
    views: [&View; 2],
    (x0, y0, x1, y1): Rect,
    hole: &[bool],
    top: &[usize],
    bottom: &[usize],
    centres: &[usize],
    steady: &[Option<Shift>],
) -> Vec<Shift> {
    let sw = x1 - x0;
    let t = f.pts.seconds();
    let dxs: Vec<isize> = (-DX_MAX..=DX_MAX).step_by(GRID as usize).collect();
    let dys: Vec<isize> = (-DY_MAX..=DY_MAX).step_by(GRID as usize).collect();
    let (nx, ny) = (dxs.len(), dys.len());
    let per_view = nx * ny;
    let states = 2 * per_view;
    let state = |s: usize| (s / per_view, dxs[s % per_view % nx], dys[s % per_view / nx]);

    // Border pixels: in every other column of the hole, the rows just above and below it,
    // every other row. A strip's border is its columns within 12 pixels of its centre.
    let columns: Vec<usize> = (0..sw)
        .filter(|&lx| top[lx] <= bottom[lx] && (lx + centres[0] - x0).is_multiple_of(2))
        .collect();
    let column_border = |lx: usize| -> (Border, Border) {
        let (gx, yt, yb) = (x0 + lx, y0 + top[lx], y0 + bottom[lx]);
        let outside = |gy: &usize| !(*gy >= y0 && *gy < y1 && hole[(gy - y0) * sw + lx]);
        let above = (yt.saturating_sub(BORDER)..yt)
            .step_by(2)
            .filter(outside)
            .map(|gy| (gx, gy))
            .collect();
        let below = (yb + 1..(yb + 1 + BORDER).min(f.h))
            .step_by(2)
            .filter(outside)
            .map(|gy| (gx, gy))
            .collect();
        (above, below)
    };
    let column_borders: Vec<(Border, Border)> =
        columns.iter().map(|&lx| column_border(lx)).collect();
    let window = |cx: usize| {
        columns
            .iter()
            .enumerate()
            .filter(move |(_, lx)| (x0 + **lx).abs_diff(cx) <= 12)
            .map(|(c, _)| c)
    };
    let borders: Vec<(Border, Border)> = centres
        .iter()
        .map(|&cx| {
            window(cx).fold((vec![], vec![]), |(mut a, mut b), c| {
                a.extend(&column_borders[c].0);
                b.extend(&column_borders[c].1);
                (a, b)
            })
        })
        .collect();

    // Cost of each state for each strip on its own: its border's mean mismatch, plus the
    // shift's size and the view's age, less a bonus for keeping last frame's choice. Columns
    // are shared by neighbouring strips, so each column's mismatch is summed once per state.
    let sums: Vec<Vec<f32>> = on_all_cores(&column_borders, |(above, below)| {
        let pts: Vec<(usize, usize)> = above.iter().chain(below).copied().collect();
        (0..states)
            .map(|s| {
                let (src, dx, dy) = state(s);
                mismatch_sum(f, views[src], &pts, dx, dy)
            })
            .collect()
    });
    let unary: Vec<Vec<f32>> = centres
        .iter()
        .map(|&cx| {
            let last = steady.get(cx / STRIP).copied().flatten();
            let cols: Vec<usize> = window(cx).collect();
            let n = cols
                .iter()
                .map(|&c| column_borders[c].0.len() + column_borders[c].1.len())
                .sum::<usize>()
                .max(1) as f32;
            (0..states)
                .map(|s| {
                    let (src, dx, dy) = state(s);
                    let age = AGE_COST * (t - views[src].t).abs().min(20.0) as f32;
                    let kept = last.is_some_and(|l| {
                        l.src == src && (l.dx - dx).abs() <= 2 && (l.dy - dy).abs() <= 2
                    });
                    cols.iter().map(|&c| sums[c][s]).sum::<f32>() / n
                        + SHIFT_COST * (dx.abs() + dy.abs()) as f32
                        + age
                        - if kept { STEADY_BONUS } else { 0.0 }
                })
                .collect()
        })
        .collect();

    // Viterbi. Moving to a neighbouring state costs STEP_COST per grid step (found for all
    // states at once with forward and backward sweeps along each axis), capped at JUMP_COST;
    // switching view costs SWITCH_COST more.
    let m = centres.len();
    let mut cost = unary[0].clone();
    let mut back = vec![vec![0usize; states]; m];
    for k in 1..m {
        let (mut msg, mut arg) = (cost.clone(), (0..states).collect::<Vec<usize>>());
        let mut relax = |to: usize, from: usize| {
            if msg[from] + STEP_COST < msg[to] {
                msg[to] = msg[from] + STEP_COST;
                arg[to] = arg[from];
            }
        };
        for base in [0, per_view] {
            for iy in 0..ny {
                let row = base + iy * nx;
                (1..nx).for_each(|ix| relax(row + ix, row + ix - 1));
                (0..nx - 1)
                    .rev()
                    .for_each(|ix| relax(row + ix, row + ix + 1));
            }
            for ix in 0..nx {
                (1..ny).for_each(|iy| relax(base + iy * nx + ix, base + (iy - 1) * nx + ix));
                (0..ny - 1)
                    .rev()
                    .for_each(|iy| relax(base + iy * nx + ix, base + (iy + 1) * nx + ix));
            }
        }
        let best = |src: usize| {
            (src * per_view..(src + 1) * per_view)
                .min_by(|&a, &b| cost[a].total_cmp(&cost[b]))
                .unwrap_or(0)
        };
        let lowest = [best(0), best(1)];
        let mut next = vec![0.0f32; states];
        for s in 0..states {
            let (src, other) = (s / per_view, 1 - s / per_view);
            let mut options = [
                (msg[s], arg[s]),
                (
                    cost[other * per_view + s % per_view] + SWITCH_COST,
                    other * per_view + s % per_view,
                ),
                (cost[lowest[src]] + JUMP_COST, lowest[src]),
                (cost[lowest[other]] + JUMP_COST + SWITCH_COST, lowest[other]),
            ];
            options.sort_by(|a, b| a.0.total_cmp(&b.0));
            next[s] = unary[k][s] + options[0].0;
            back[k][s] = options[0].1;
        }
        cost = next;
    }
    let mut chosen = vec![
        (0..states)
            .min_by(|&a, &b| cost[a].total_cmp(&cost[b]))
            .unwrap_or(0);
        m
    ];
    for k in (1..m).rev() {
        chosen[k - 1] = back[k][chosen[k]];
    }

    // Refine: the shift to the pixel, then the top and bottom on their own (to the pixel and
    // half pixel), and the misfit that's left.
    let picks: Vec<(usize, &(Border, Border))> = chosen.iter().copied().zip(&borders).collect();
    on_all_cores(&picks, |&(s, (above, below))| {
        let (src, dx0, dy0) = state(s);
        let view = views[src];
        let pts: Vec<(usize, usize)> = above.iter().chain(below).copied().collect();
        let near = |dx: isize, dy: isize| (dx.clamp(-DX_MAX, DX_MAX), dy.clamp(-DY_MAX, DY_MAX));
        // The cheapest candidate (the first, on a tie).
        let cheapest = |candidates: Vec<(f32, (f32, f32))>| {
            candidates
                .into_iter()
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|c| c.1)
        };
        let pixel = (-1..=1)
            .flat_map(|ddy| (-1..=1).map(move |ddx| near(dx0 + ddx, dy0 + ddy)))
            .map(|(dx, dy)| {
                (
                    mismatch(f, view, &pts, dx, dy) + SHIFT_COST * (dx.abs() + dy.abs()) as f32,
                    (dx as f32, dy as f32),
                )
            })
            .collect();
        let (dx, dy) = cheapest(pixel).map_or((dx0, dy0), |(x, y)| (x as isize, y as isize));
        let refine = |pts: &[(usize, usize)]| -> (f32, f32) {
            if pts.len() < 8 {
                return (dx as f32, dy as f32);
            }
            let leaning = (-2..=2)
                .flat_map(|ddy| (-4..=4isize).map(move |ddx| (ddx, ddy)))
                .map(|(ddx, ddy)| {
                    let (x, y) = near(dx + ddx, dy + ddy);
                    (
                        mismatch(f, view, pts, x, y) + LEAN_COST * (ddx.abs() + ddy.abs()) as f32,
                        (x as f32, y as f32),
                    )
                })
                .collect();
            let (bx, by) = cheapest(leaning).unwrap_or((dx as f32, dy as f32));
            let halves = [-0.5f32, 0.0, 0.5];
            let half = halves
                .iter()
                .flat_map(|&hy| halves.iter().map(move |&hx| (hx, hy)))
                .map(|(hx, hy)| {
                    let (x, y) = (bx + hx, by + hy);
                    let luma = pts
                        .iter()
                        .map(|&(gx, gy)| {
                            (f.y[gy * f.w + gx] as f32
                                - view.sample_y(gx as f32 + x, gy as f32 + y))
                            .abs()
                        })
                        .sum::<f32>();
                    (
                        luma / pts.len() as f32 + HALF_COST * (hx.abs() + hy.abs()),
                        (x, y),
                    )
                })
                .collect();
            cheapest(half).unwrap_or((bx, by))
        };
        let (top, bottom) = (refine(above), refine(below));
        Shift {
            src,
            dx,
            dy,
            top,
            bottom,
            misfit: misfit(f, view, above, top, below, bottom),
        }
    })
}

/// `f` over `items`, in order, split across the machine's cores. The strips of a box are
/// scored independently, so this changes only how fast, never the result.
fn on_all_cores<T: Sync, U: Send>(items: &[T], f: impl Fn(&T) -> U + Sync) -> Vec<U> {
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let size = items.len().div_ceil(cores).max(1);
    std::thread::scope(|s| {
        let parts: Vec<_> = items
            .chunks(size)
            .map(|part| s.spawn(|| part.iter().map(&f).collect::<Vec<U>>()))
            .collect();
        parts
            .into_iter()
            .flat_map(|p| p.join().unwrap_or_default())
            .collect()
    })
}

/// Mean difference between the frame and a view shifted by (dx, dy), at border pixels: luma,
/// plus half the chroma difference.
fn mismatch(f: &Frame, view: &View, pts: &[(usize, usize)], dx: isize, dy: isize) -> f32 {
    mismatch_sum(f, view, pts, dx, dy) / pts.len().max(1) as f32
}

/// The same, summed instead of averaged.
fn mismatch_sum(f: &Frame, view: &View, pts: &[(usize, usize)], dx: isize, dy: isize) -> f32 {
    let (x0, y0, x1, y1) = view.rect;
    let d = |a: u8, b: u8| (a as i32 - b as i32).abs() as f32;
    let mut sum = 0.0;
    for &(gx, gy) in pts {
        let sx = (gx as isize + dx).clamp(x0 as isize, x1 as isize - 1) as usize;
        let sy = (gy as isize + dy).clamp(y0 as isize, y1 as isize - 1) as usize;
        let (c, v) = ((gy / 2) * f.w + gx / 2 * 2, view.at(sx, sy));
        sum += d(f.y[gy * f.w + gx], v[0]) + 0.5 * (d(f.uv[c], v[1]) + d(f.uv[c + 1], v[2]));
    }
    sum
}

/// How badly the refined shifts fit: mean luma difference at the border, after taking out the
/// average difference (so an overall change in brightness doesn't count).
fn misfit(
    f: &Frame,
    view: &View,
    above: &[(usize, usize)],
    top: (f32, f32),
    below: &[(usize, usize)],
    bottom: (f32, f32),
) -> f32 {
    let spread = |pts: &[(usize, usize)], (dx, dy): (f32, f32)| -> (f32, usize) {
        let d: Vec<f32> = pts
            .iter()
            .map(|&(gx, gy)| {
                f.y[gy * f.w + gx] as f32 - view.sample_y(gx as f32 + dx, gy as f32 + dy)
            })
            .collect();
        let mean = d.iter().sum::<f32>() / d.len().max(1) as f32;
        (d.iter().map(|v| (v - mean).abs()).sum(), d.len())
    };
    let ((a, na), (b, nb)) = (spread(above, top), spread(below, bottom));
    (a + b) / (na + nb).max(1) as f32
}
