//! Text that comes and goes (`Subtitles`).
//!
//! On a static camera, the scene behind a subtitle is seen just before it appears and just
//! after it goes: two clean views. While a subtitle is on screen, the pixels it covers (its
//! plate and the letters on it, or just the letters) are filled from those views, each strip
//! shifted to line up with how the scene has moved since (`fill::align`). Where no shift fits,
//! because something behind it changed in a way no shift explains, they're filled with
//! patches of texture from around it (`fill::patch`). Either way the fill is blended in so it
//! meets the real picture without a seam (`fill::blend`).
//!
//! Subtitles often follow each other with barely a gap, so the views belong to a run of
//! subtitles with no clear moment between them, not to each one.
//!
//! The views are frames from the video, needed before the frames they clean, so they're
//! loaded part by part: `views_needed` says which moments a stretch of video needs, and
//! `load_views` takes those frames. Frames must then be given to `apply` in order: each
//! strip's choice is kept from one frame to the next, so the fill holds steady.

mod plate;

use crate::mask::{grow, touches, union, Rect};
use crate::remove::fill::{align, blend, patch, Shift, View, REACH, STRIP};
use crate::{Detection, Frame, Span};
use plate::{plate, plate_rows};

/// Text within this many seconds of a span still counts as on screen, in case a span's
/// detected start or end is a little off. Short: just past a subtitle, its box would still
/// replace whatever changed under it, like a person moving.
const SPAN_MARGIN: f64 = 0.15;
/// A view is taken at least this many seconds from any subtitle, in case one appears a little
/// before or goes a little after it was detected. Subtitles closer together than twice this
/// are one run.
const CLEAR: f64 = 0.35;
/// A pixel counts as overlay when it differs from both views by more than this.
const DIFF_LUMA: i32 = 16;
const DIFF_CHROMA: i32 = 10;
/// How far the overlay is grown to catch its soft edges, in luma pixels.
const EDGE_GROW: usize = 2;
/// Text without a plate often has a soft glow or shadow, fading into the scene: within half a
/// text line of the letters, any pixel still this far from both views (luma) is part of it.
const FAINT_LUMA: i32 = 6;

/// Text that comes and goes, and the clean views to replace it from.
pub struct Subtitles {
    /// Every appearance, with its box padded to catch shadows and plates, in order of start.
    spans: Vec<Text>,
    /// Each track's plate colour (Y, Cb, Cr), if its text sits on a solid box.
    plates: Vec<Option<[u8; 3]>>,
    /// Runs of subtitles with no clear moment between them: (first start, last end), in order.
    runs: Vec<(f64, f64)>,
    /// The part of the frame views cover: every subtitle's box, plus room to shift into.
    area: Rect,
    /// The scene from frames sampled across the video (each pixel's median when no text was on
    /// it): stands in for a view where there's no clear moment, at the very start or end.
    median: View,
    /// Views loaded for the current part of the video, in time order.
    views: Vec<View>,
    /// Each strip's choice in the previous frame (by x / `STRIP`), so the fill holds steady.
    steady: Vec<Option<Shift>>,
}

/// One appearance of a subtitle.
#[derive(Clone, Copy)]
struct Text {
    start: f64,
    end: f64,
    /// Padded to catch shadows and plates.
    bbox: Rect,
    /// Height of the text itself, unpadded.
    line: usize,
    /// Which detection it belongs to.
    track: usize,
}

impl Subtitles {
    /// Prepare to remove the text that comes and goes in `detections`; None if there's none.
    /// `frames` (sampled across the video) give the fallback view and each track's plate.
    pub fn fit(frames: &[Frame], detections: &[&Detection]) -> Option<Subtitles> {
        let first = frames.first()?;
        let (w, h) = (first.w, first.h);
        let tracks: Vec<&[Span]> = detections
            .iter()
            .filter(|d| !d.spans.is_empty())
            .map(|d| &d.spans[..])
            .collect();
        let mut spans: Vec<Text> = vec![];
        for (track, d) in tracks.iter().enumerate() {
            // Pad by 60% of the text height (at least the track's usual line height, since a
            // word like "no" boxes shorter than its plate): catches shadows, outlines, plates.
            let mut heights: Vec<usize> = d.iter().map(|s| s.bbox.3 - s.bbox.1).collect();
            let usual = *heights.select_nth_unstable(d.len() / 2).1;
            for &s in d.iter() {
                let line = s.bbox.3 - s.bbox.1;
                let p = line.max(usual) * 6 / 10 + 4;
                // Even edges, so every chroma pixel is wholly in or out.
                let (lo, hi) = (
                    |v: usize| v.saturating_sub(p) & !1,
                    |v: usize, end: usize| ((v + p + 1) & !1).min(end),
                );
                let bbox = (lo(s.bbox.0), lo(s.bbox.1), hi(s.bbox.2, w), hi(s.bbox.3, h));
                spans.push(Text {
                    start: s.start,
                    end: s.end,
                    bbox,
                    line,
                    track,
                });
            }
        }
        if spans.is_empty() {
            return None;
        }
        // The lines of one subtitle are found as separate boxes, but its plate runs between
        // and around them: give each box the whole subtitle's (everything on screen with it
        // that touches it), so all of the plate is removed.
        let mut grew = true;
        while grew {
            grew = false;
            for a in 0..spans.len() {
                for b in 0..spans.len() {
                    let (sa, sb) = (spans[a], spans[b]);
                    // On screen together for most of the shorter one's time: lines of one
                    // subtitle, not the next subtitle that follows it.
                    let shared = sa.end.min(sb.end) - sa.start.max(sb.start);
                    let together = shared > 0.5 * (sa.end - sa.start).min(sb.end - sb.start);
                    if together && touches(sa.bbox, sb.bbox) && union(sa.bbox, sb.bbox) != sa.bbox {
                        spans[a].bbox = union(sa.bbox, sb.bbox);
                        spans[a].line = sa.line.min(sb.line);
                        grew = true;
                    }
                }
            }
        }
        spans.sort_by(|a, b| a.start.total_cmp(&b.start));

        let mut runs: Vec<(f64, f64)> = vec![];
        for s in &spans {
            match runs.last_mut() {
                Some(run) if s.start - CLEAR <= run.1 + CLEAR => run.1 = run.1.max(s.end),
                _ => runs.push((s.start, s.end)),
            }
        }

        let all = spans.iter().fold(spans[0].bbox, |a, s| union(a, s.bbox));
        let area = (
            all.0.saturating_sub(REACH) & !1,
            all.1.saturating_sub(REACH) & !1,
            ((all.2 + REACH + 1) & !1).min(w),
            ((all.3 + REACH + 1) & !1).min(h),
        );
        let median = median(frames, &spans, area);
        let plates = tracks.iter().map(|d| plate(frames, d, &median)).collect();
        Some(Subtitles {
            spans,
            plates,
            runs,
            area,
            median,
            views: vec![],
            steady: vec![None; w / STRIP + 2],
        })
    }

    /// The moments (seconds, ascending) whose frames are needed as views to clean the video
    /// from `from` to `to` seconds: just before and just after each run of subtitles in it.
    pub fn views_needed(&self, from: f64, to: f64) -> Vec<f64> {
        let mut times: Vec<f64> = self
            .runs
            .iter()
            .filter(|r| r.0 - SPAN_MARGIN <= to && r.1 + SPAN_MARGIN >= from)
            .flat_map(|r| [r.0 - CLEAR, r.1 + CLEAR])
            .filter(|&t| t >= 0.0)
            .collect();
        times.sort_by(f64::total_cmp);
        times.dedup();
        times
    }

    /// Take the frames for `views_needed` (in any order; missing ones fall back to the median
    /// view), replacing any loaded before.
    pub fn load_views(&mut self, frames: &[Frame]) {
        self.views = frames.iter().map(|f| View::of(f, self.area)).collect();
        self.views.sort_by(|a, b| a.t.total_cmp(&b.t));
    }

    /// Remove on-screen text from the next frame, in place. Frames must arrive in order.
    pub fn apply(&mut self, f: &mut Frame) {
        let t = f.pts.seconds();
        // Boxes on screen together that touch (the lines of one subtitle) are handled as one,
        // so the border the fill is lined up and blended along lies outside the whole plate.
        let mut boxes: Vec<Text> = vec![];
        for &s in self
            .spans
            .iter()
            .filter(|s| s.start - SPAN_MARGIN <= t && t <= s.end + SPAN_MARGIN)
        {
            let mut b = s;
            while let Some(k) = boxes.iter().position(|o| touches(o.bbox, b.bbox)) {
                let o = boxes.swap_remove(k);
                b = Text {
                    bbox: union(b.bbox, o.bbox),
                    line: b.line.min(o.line),
                    ..b
                };
            }
            boxes.push(b);
        }
        let Some(&(start, end)) = self
            .runs
            .iter()
            .find(|r| r.0 - CLEAR <= t && t <= r.1 + CLEAR)
            .filter(|_| !boxes.is_empty())
        else {
            self.steady.fill(None);
            return;
        };
        let before = self
            .views
            .iter()
            .rev()
            .find(|v| v.t <= start)
            .unwrap_or(&self.median);
        let after = self
            .views
            .iter()
            .find(|v| v.t >= end)
            .unwrap_or(&self.median);

        for b in boxes {
            let (x0, y0, x1, y1) = b.bbox;
            let (sw, sh) = (x1 - x0, y1 - y0);
            // Overlay: differs from the scene both before and after (so a part of the scene
            // that moved, but matches either view, isn't mistaken for it). On a plate, only the
            // plate and the letters on it: elsewhere a difference is the scene having moved.
            // Grown to catch soft edges, where it blends into the scene.
            let pixels = (y0..y1).flat_map(|y| (x0..x1).map(move |x| (x, y)));
            let hole: Vec<bool> = pixels
                .map(|(x, y)| differs(f, before, x, y) && differs(f, after, x, y))
                .collect();
            let hole = match self.plates[b.track] {
                Some(p) => plate_rows(f, &hole, b.bbox, p, b.line),
                // Take in the faint outer glow too, so the fill is blended from beyond it:
                // left out, its darkness at the hole's edge would be spread over the fill.
                None => {
                    let near = grow(&hole, sw, sh, b.line / 2);
                    let faint = |k: usize| {
                        let (x, y) = (x0 + k % sw, y0 + k / sw);
                        let d = |v: &View| {
                            (f.y[y * f.w + x] as i32 - v.at(x, y)[0] as i32).abs() > FAINT_LUMA
                        };
                        d(before) && d(after)
                    };
                    (0..sw * sh)
                        .map(|k| hole[k] || (near[k] && faint(k)))
                        .collect()
                }
            };
            let hole = grow(&hole, sw, sh, EDGE_GROW);
            let columns = (0..sw).filter(|&x| (0..sh).any(|y| hole[y * sw + x]));
            if columns.take(2).count() < 2 {
                continue;
            }
            let (mut fill, misfit) = align(f, [before, after], b.bbox, &hole, &mut self.steady);
            if misfit.contains(&true) {
                patch(f, b.bbox, &hole, &misfit, &mut fill);
            }
            blend(f, b.bbox, &hole, &fill);
        }
    }
}

/// The scene in `area` from frames sampled across the video: each pixel's median over the
/// frames where no subtitle covered it.
fn median(frames: &[Frame], spans: &[Text], area: Rect) -> View {
    let w = frames[0].w;
    let (x0, y0, x1, y1) = area;
    // Per sampled frame, the boxes on screen then (usually none or one).
    let active: Vec<Vec<Rect>> = frames
        .iter()
        .map(|f| {
            let t = f.pts.seconds();
            spans
                .iter()
                .filter(|s| s.start <= t && t <= s.end)
                .map(|s| s.bbox)
                .collect()
        })
        .collect();
    let clear = |k: usize, x: usize, y: usize| {
        !active[k]
            .iter()
            .any(|b| x >= b.0 && x < b.2 && y >= b.1 && y < b.3)
    };
    let median = |values: &mut Vec<u8>, fallback: u8| {
        let mid = values.len() / 2;
        if values.is_empty() {
            fallback
        } else {
            *values.select_nth_unstable(mid).1
        }
    };
    let (mut y, mut uv) = (vec![0u8; w * frames[0].h], vec![128u8; w * frames[0].h / 2]);
    let mut values = Vec::with_capacity(frames.len());
    for py in y0..y1 {
        for px in x0..x1 {
            let i = py * w + px;
            values.clear();
            values.extend(
                frames
                    .iter()
                    .enumerate()
                    .filter(|&(k, _)| clear(k, px, py))
                    .map(|(_, f)| f.y[i]),
            );
            y[i] = median(&mut values, 0);
            if px % 2 == 0 && py % 2 == 0 {
                let c = (py / 2) * w + px;
                for k in 0..2 {
                    values.clear();
                    values.extend(
                        frames
                            .iter()
                            .enumerate()
                            .filter(|&(j, _)| clear(j, px, py))
                            .map(|(_, f)| f.uv[c + k]),
                    );
                    uv[c + k] = median(&mut values, 128);
                }
            }
        }
    }
    // Its age is unknown: as old as views get.
    View::of_planes(&y, &uv, w, area, f64::INFINITY)
}

/// Whether a frame pixel differs from a view of the scene.
fn differs(f: &Frame, view: &View, x: usize, y: usize) -> bool {
    let c = (y / 2) * f.w + x / 2 * 2;
    let v = view.at(x, y);
    let d = |now: u8, then: u8| (now as i32 - then as i32).abs();
    d(f.y[y * f.w + x], v[0]) > DIFF_LUMA
        || d(f.uv[c], v[1]) > DIFF_CHROMA
        || d(f.uv[c + 1], v[2]) > DIFF_CHROMA
}
