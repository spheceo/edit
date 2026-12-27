//! Lettering the samples miss. Six samples a second never see a pop-up of a
//! few frames, and the first and last frames of a fade or a zoom don't carry
//! the strokes a sample learned (#235, #236). This looks at every frame.
//!
//! A bright row is only lettering burned in if it comes or goes while the
//! picture around it stays: a sign, a window or a light leaves with the scene
//! it's in. One that starts or ends on a cut, or beyond the window, needs its
//! other end to show it. Off-centre lettering, which the samples leave alone,
//! is only said, for a guide to ask for: on eight pieces of real footage all
//! nine such finds were a treetop, a sleeve or a wind chime. Two frames or
//! less can't be read, and taking them out blinks.
//! Lettering that slides out of its place moves with the scene, and one that
//! comes back to it with nothing in between is a lamp, a camera's REC or a
//! sign a car passed in front of.
//!
//! What's found only fills the frames where the sampled caption wasn't
//! repaired, so a frame that came out right stays as it was.

use super::{
    captions::{Cue, Entry},
    glyph, patch,
};
use crate::{
    mask::{overlaps, union, Rect},
    Frame,
};
use std::collections::VecDeque;

/// How far a fade is followed past the frames its strokes are read on.
const FAINT_SECONDS: f64 = 0.35;
/// Whole frames held back for that, at most.
const HELD_BYTES: usize = 80_000_000;
/// Rows followed at once. A picture with more is foliage or a crowd.
const FOLLOWED: usize = 16;
/// Frames a line's strokes are read from.
const SAMPLES: usize = 8;
/// The share of its strokes a line shows while it's on (`Cue::score`).
const ON: usize = 69;
/// Lines lower than this share of the picture's height aren't words to read.
const SMALL: usize = 72;
/// How much of a line still counts as there while it fades.
const FAINT: f64 = 0.1;

/// What the frame past one end of a row's life says about it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum End {
    /// The lettering went and the picture around it stayed.
    Alone,
    /// The whole picture changed.
    Cut,
    /// It slid out of its place, with whatever it's written on.
    Slid,
    /// It went, and so did some of the picture around it. Or none of the
    /// picture moves at all, as on a title card.
    Unclear,
    /// Beyond the frames there are.
    Unseen,
}

struct Run {
    cue: Cue,
    class: usize,
    /// Frame numbers, faint ones included.
    first: usize,
    last: usize,
    /// Frames its strokes were read on.
    count: usize,
    solid: usize,
    start: End,
    end: End,
    samples: Vec<Frame>,
    every: usize,
}

/// One line of lettering with the frames it's on.
#[derive(Clone)]
pub(super) struct Flash {
    pub entry: Entry,
    pub span: [f64; 2],
    /// Burned in by its own evidence. The rest are only for a guide.
    pub proven: bool,
    /// Not proven, but one end came or went by itself: worth a look.
    pub likely: bool,
    count: usize,
}

/// The lettering of one window, found once and kept for each fit of it.
#[derive(Clone, Default)]
pub struct Flashes(pub(super) Vec<Flash>);

impl Flashes {
    /// Pixels held by the fills, for a caller that bounds what it keeps.
    pub fn area(&self) -> usize {
        self.0
            .iter()
            .map(|f| {
                let (l, t, r, b) = f.entry.bounds();
                (r - l) * (b - t)
            })
            .sum()
    }
}

/// Reads a window's frames in order, one at a time.
pub struct Scan {
    fps: f64,
    hold: usize,
    /// The number of the next frame.
    at: usize,
    held: VecDeque<Frame>,
    runs: Vec<Run>,
    /// Gone from the picture, waiting for the frames that say how.
    going: Vec<Run>,
    found: Vec<Flash>,
}

/// The rows around a line of a frame. The rest of the picture is never
/// touched, so it takes no memory.
fn strip(f: &Frame, (_, t, _, b): Rect) -> Frame {
    let pad = f.h / 7;
    let (t, b) = (
        t.saturating_sub(pad) & !1,
        (b + pad).next_multiple_of(2).min(f.h),
    );
    let mut out = Frame {
        w: f.w,
        h: f.h,
        y: vec![0; f.y.len()],
        uv: vec![0; f.uv.len()],
        pts: f.pts,
    };
    out.y[t * f.w..b * f.w].copy_from_slice(&f.y[t * f.w..b * f.w]);
    out.uv[t / 2 * f.w..b / 2 * f.w].copy_from_slice(&f.uv[t / 2 * f.w..b / 2 * f.w]);
    out
}

/// How much of the way from `off` to `on` the line's strokes are in `f`. A
/// fade dims them all alike. Other words cover some and leave the rest, so
/// it's the lower quarter that counts.
fn strength(cue: &Cue, off: &Frame, on: &Frame, f: &Frame) -> f64 {
    let mut each = cue
        .probe
        .iter()
        .filter_map(|&p| {
            let whole = f64::from(on.y[p]) - f64::from(off.y[p]);
            (whole.abs() >= 20.).then(|| (f64::from(f.y[p]) - f64::from(off.y[p])) / whole)
        })
        .collect::<Vec<_>>();
    if each.len() * 2 < cue.probe.len() {
        return 0.;
    }
    let low = each.len() / 4;
    *each.select_nth_unstable_by(low, f64::total_cmp).1
}

/// What's past one end of a line's life.
struct Past {
    /// Frames more that show it in full, and after those faintly.
    full: usize,
    faint: usize,
    end: End,
}

/// Follows a line past one end of its life. `beyond` starts with the frame
/// next to it.
fn past<'a>(cue: &Cue, on: &Frame, beyond: impl Iterator<Item = &'a Frame>) -> Past {
    let beyond = beyond.collect::<Vec<_>>();
    // The row it was found by can take a few frames to stand out.
    let full = beyond.iter().take_while(|f| cue.score(f) > ON).count();
    let on = full.checked_sub(1).map_or(on, |last| beyond[last]);
    let beyond = &beyond[full..];
    let ends = |faint, end| Past { full, faint, end };
    let Some(next) = beyond.first() else {
        return ends(0, End::Unseen);
    };
    if cue.surroundings(next, on).gone() {
        return ends(0, End::Cut);
    }
    // The next words can cover half of these by chance, but all at once. A
    // sign slides out of its place a little on each frame, or a pan throws it
    // out whole and it's close by.
    let left = cue.score(next);
    if left > 40 && cue.score(on) < left + 30 {
        return ends(0, End::Slid);
    }
    // Only as far as the same scene goes.
    let scene = beyond
        .windows(2)
        .take_while(|s| !cue.surroundings(s[1], s[0]).gone())
        .count();
    let off = beyond[scene];
    let mut left = 1.;
    let mut slope = 0.;
    let mut faint = 0;
    for f in &beyond[..scene] {
        let now = strength(cue, off, on, f);
        if now < FAINT {
            // The end of a fade is lost in what moves behind it.
            faint += usize::from(faint > 0 && left - slope > 0.03);
            break;
        }
        (left, slope) = (now, left - now);
        faint += 1;
    }
    let near = cue.surroundings(beyond[faint], on);
    let moves = near.move_a_little() || cue.surroundings(off, on).move_a_little();
    ends(
        faint,
        if cue.moved(next) {
            End::Slid
        } else if near.stay() && moves {
            End::Alone
        } else {
            End::Unclear
        },
    )
}

/// Letters, rather than a strip of lights or the slats of a fence: several
/// marks of about the line's height, most of them open shapes.
fn lettered(f: &Frame, cue: &Cue, class: usize) -> bool {
    let (l, t, r, b) = cue.rect;
    let (cols, rows) = ((r - l).div_ceil(2) + 2, (b - t).div_ceil(2) + 2);
    let mut on = vec![false; cols * rows];
    for (j, y) in (t..b).step_by(2).enumerate() {
        for (i, x) in (l..r).step_by(2).enumerate() {
            on[(j + 1) * cols + i + 1] =
                glyph::color(f, x, y) == class && f.y[y * f.w + x].abs_diff(cue.ink[0]) < 45;
        }
    }
    let (mut marks, mut open, mut wide) = (0, 0, 0);
    let mut todo = Vec::new();
    for seed in 0..on.len() {
        if !std::mem::take(&mut on[seed]) {
            continue;
        }
        todo.push(seed);
        let (mut x0, mut y0, mut x1, mut y1, mut n) = (cols, rows, 0, 0, 0);
        while let Some(i) = todo.pop() {
            let (x, y) = (i % cols, i / cols);
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
            n += 1;
            for j in [i - cols, i - 1, i + 1, i + cols] {
                if std::mem::take(&mut on[j]) {
                    todo.push(j);
                }
            }
        }
        if (y1 - y0) * 5 >= (rows - 2) * 2 {
            marks += 1;
            open += usize::from(n * 4 < (x1 - x0) * (y1 - y0) * 3);
            wide = wide.max(x1 - x0);
        }
    }
    // One long shape is a kerb or a sleeve.
    marks >= 3 && open * 3 >= marks && wide * 2 < cols
}

impl Scan {
    pub fn new((w, h): (usize, usize), fps: f64) -> Self {
        let most = HELD_BYTES / (w * h * 3 / 2).max(1);
        Self {
            fps,
            hold: ((FAINT_SECONDS * fps).round() as usize).clamp(3, most.max(3)),
            at: 0,
            held: VecDeque::new(),
            runs: Vec::new(),
            going: Vec::new(),
            found: Vec::new(),
        }
    }

    /// The frame numbered `n`, while it's held.
    fn frame(&self, n: usize) -> Option<&Frame> {
        self.held.get((n + self.held.len()).checked_sub(self.at)?)
    }

    pub fn push(&mut self, f: Frame) {
        let at = self.at;
        for i in (0..self.runs.len()).rev() {
            let run = &mut self.runs[i];
            if run.cue.score(&f) <= ON {
                let run = self.runs.swap_remove(i);
                self.going.push(run);
                continue;
            }
            run.last = at;
            run.count += 1;
            if run.count.is_multiple_of(run.every) {
                if run.samples.len() == SAMPLES {
                    let mut n = 0;
                    run.samples.retain(|_| {
                        n += 1;
                        n % 2 == 1
                    });
                    run.every *= 2;
                }
                run.samples.push(strip(&f, run.cue.rect));
            }
        }
        for (rect, class, hits) in lines(&f) {
            if self.runs.len() == FOLLOWED {
                break;
            }
            let more = f.h / 20;
            if self.runs.iter().any(|run| {
                let (l, t, r, b) = run.cue.rect;
                overlaps(run.cue.rect, rect)
                    && l <= rect.0 + more
                    && rect.2 <= r + more
                    && t <= rect.1 + more
                    && rect.3 <= b + more
            }) {
                continue;
            }
            let Some(cue) = Cue::inside(&f, rect, class, hits, &[]) else {
                continue;
            };
            // Read again, it has to find itself.
            if cue.score(&f) <= ON {
                continue;
            }
            let before = past(&cue, &f, self.held.iter().rev().take(self.hold));
            let solid = at - before.full;
            self.runs.push(Run {
                class,
                first: solid - before.faint,
                last: at,
                count: before.full + 1,
                solid,
                start: before.end,
                end: End::Unseen,
                samples: vec![strip(&f, rect)],
                every: 1,
                cue,
            });
        }
        self.held.push_back(f);
        self.at += 1;
        if self.held.len() > self.hold + 1 {
            self.held.pop_front();
        }
        for i in (0..self.going.len()).rev() {
            if self.going[i].last + self.hold < self.at {
                let run = self.going.swap_remove(i);
                self.close(run);
            }
        }
    }

    fn close(&mut self, mut run: Run) {
        if let Some(on) = self.frame(run.last) {
            let from = run.last + 1 + self.held.len() - self.at;
            let after = past(&run.cue, on, self.held.range(from..));
            run.last += after.full + after.faint;
            run.count += after.full;
            run.end = after.end;
        }
        let (w, h) = (run.samples[0].w, run.samples[0].h);
        let (l, t, r, _) = run.cue.rect;
        let ends = [run.start, run.end];
        let alone = ends.iter().filter(|e| **e == End::Alone).count();
        let centred = (l + r).abs_diff(w) <= w / 6 && l <= w * 53 / 100 && r >= w * 47 / 100;
        let own = t >= h / 4 && !ends.contains(&End::Slid) && centred && alone > 0;
        let middle = &run.samples[run.samples.len() / 2];
        // Its first frame can be half faded in.
        let cue = Cue::inside(middle, run.cue.rect, run.class, run.cue.strength, &[])
            .filter(|cue| cue.score(&run.samples[0]) > ON)
            .unwrap_or(run.cue);
        if (cue.white && cue.ink[0] < 190) || !lettered(middle, &cue, run.class) {
            return;
        }
        let Some(entry) = Entry::read(&run.samples, cue, None, &[], false) else {
            return;
        };
        let (_, top, _, bottom) = entry.bounds();
        let readable = run.count > 2 && (bottom - top) * SMALL >= h;
        let proven = own && readable;
        let time = |frame: usize| (frame as f64 - 0.25) / self.fps;
        // Lifting a plate that isn't quite there yet would leave it bright.
        let span = if entry.see_through() {
            [time(run.solid), time(run.solid + run.count)]
        } else {
            [time(run.first), time(run.last + 1)]
        };
        self.found.push(Flash {
            entry: entry.solid([time(run.solid), time(run.solid + run.count)]),
            span,
            proven,
            likely: !proven && readable && alone > 0 && !ends.contains(&End::Slid),
            count: run.count,
        });
    }

    pub fn finish(mut self) -> Flashes {
        for run in std::mem::take(&mut self.going) {
            self.close(run);
        }
        for run in std::mem::take(&mut self.runs) {
            self.close(run);
        }
        let found = self.found;
        let again = found
            .iter()
            .map(|one| {
                found.iter().any(|other| {
                    let (a, b) = if one.span[0] < other.span[0] {
                        (one, other)
                    } else {
                        (other, one)
                    };
                    a.span[1] < b.span[0]
                        && one.entry.is(&other.entry)
                        // The next words of a caption, and then a word again.
                        && !found.iter().any(|c| {
                            c.span[0] >= a.span[1] - 0.05
                                && c.span[1] <= b.span[0] + 0.05
                                && overlaps(c.entry.bounds(), one.entry.bounds())
                                && !c.entry.is(&one.entry)
                        })
                })
            })
            .collect::<Vec<_>>();
        Flashes(
            found
                .into_iter()
                .zip(again)
                .map(|(one, again)| Flash {
                    proven: one.proven && !again,
                    likely: one.likely && !again,
                    ..one
                })
                // What only a guide could ask for has to be brief: the
                // samples see the rest.
                .filter(|one| one.proven || one.count as f64 <= self.fps)
                .collect(),
        )
    }
}

/// The rows of a frame, those of one line or of two together as one.
fn lines(f: &Frame) -> Vec<(Rect, usize, usize)> {
    let (w, h) = (f.w, f.h);
    let margin = (h / 230).max(2) * 5;
    let all = (margin, h / 12, w - margin, h - 2);
    let mut out: Vec<(Rect, usize, usize)> = Vec::new();
    let mut rows = glyph::rows(f, Some(all), &[], None);
    rows.sort_unstable_by_key(|r| (r.rect.1, r.rect.0));
    for row in rows {
        let near = patch::pad(row.rect, h / 40, (w, h));
        if let Some((rect, _, hits)) = out.iter_mut().find(|(rect, class, _)| {
            *class == row.class
                && overlaps(*rect, near)
                && union(*rect, row.rect).3 - union(*rect, row.rect).1 <= h / 5
        }) {
            *rect = union(*rect, row.rect);
            *hits += row.hits;
        } else {
            out.push((row.rect, row.class, row.hits));
        }
    }
    out.sort_unstable_by_key(|(_, _, hits)| std::cmp::Reverse(*hits));
    out
}
