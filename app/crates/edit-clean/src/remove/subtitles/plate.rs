//! The solid box ("plate") some subtitles sit on. Replacing just the plate, not everything
//! around the text that differs from the scene without it, leaves the real scene next to it
//! alone.

use super::differs;
use crate::mask::Rect;
use crate::remove::fill::View;
use crate::{Frame, Span};

/// Text sits on a plate when one colour, unlike the scene, covers this share of its box.
const PLATE_COVER: f32 = 0.5;
/// How far a pixel may be from the plate colour (luma, chroma) and still be plate.
const PLATE_LUMA: i32 = 24;
const PLATE_CHROMA: i32 = 12;
/// A row of a plate is mostly plate colour: at least this share, the rest being letters.
const PLATE_SHARE: usize = 30;

/// A track's plate colour, if its text sits on a solid box: one colour, unlike the scene
/// (`clean`), covering most of the text's box whenever it's on screen.
pub(super) fn plate(frames: &[Frame], spans: &[Span], clean: &View) -> Option<[u8; 3]> {
    let (mut seen, mut px) = (0usize, vec![]);
    for f in frames {
        let t = f.pts.seconds();
        for s in spans.iter().filter(|s| s.start <= t && t <= s.end) {
            for y in (s.bbox.1..s.bbox.3).step_by(2) {
                for x in (s.bbox.0..s.bbox.2).step_by(2) {
                    let (i, c) = (y * f.w + x, (y / 2) * f.w + x / 2 * 2);
                    seen += 1;
                    if differs(f, clean, x, y) {
                        px.push([f.y[i], f.uv[c], f.uv[c + 1]]);
                    }
                }
            }
        }
    }
    if seen == 0 || px.is_empty() {
        return None;
    }
    let mut bins = [0usize; 34];
    px.iter().for_each(|p| bins[p[0] as usize / 8 + 1] += 1);
    let b = (1..33).max_by_key(|&b| bins[b - 1] + bins[b] + bins[b + 1])?;
    if ((bins[b - 1] + bins[b] + bins[b + 1]) as f32) < PLATE_COVER * seen as f32 {
        return None;
    }
    let mut on: Vec<[u8; 3]> = px
        .into_iter()
        .filter(|p| (p[0] as usize / 8 + 1).abs_diff(b) <= 1)
        .collect();
    if on.is_empty() {
        return None;
    }
    let mid = on.len() / 2;
    Some(std::array::from_fn(|k| {
        on.select_nth_unstable_by_key(mid, |p| p[k]).1[k]
    }))
}

/// The plate in a box, row by row: each row's run of plate-coloured pixels (bridging gaps up
/// to a text line wide, for letters) with the most overlay in it, filled whole so the letters
/// on it go too. Plate colour alone, not overlay, links a run: where the scene behind is as
/// dark as the plate, the plate there doesn't differ from the scene. But a run needs a
/// text line's worth of overlay, or it's dark scene, not a plate.
pub(super) fn plate_rows(
    f: &Frame,
    hit: &[bool],
    (x0, y0, x1, y1): Rect,
    p: [u8; 3],
    line: usize,
) -> Vec<bool> {
    let (w, sw) = (f.w, x1 - x0);
    let gap = line.max(2);
    let near = |a: u8, b: u8, tol: i32| (a as i32 - b as i32).abs() <= tol;
    let mut out = vec![false; hit.len()];
    for y in y0..y1 {
        let row = (y - y0) * sw;
        let is_plate = |x: usize| {
            let (i, c) = (y * w + x, (y / 2) * w + x / 2 * 2);
            near(f.y[i], p[0], PLATE_LUMA)
                && near(f.uv[c], p[1], PLATE_CHROMA)
                && near(f.uv[c + 1], p[2], PLATE_CHROMA)
        };
        // Runs as (start, end, plate pixels, of which overlay): the best so far and the current.
        let mut best = (0, 0, 0, 0);
        let mut run: Option<(usize, usize, usize, usize)> = None;
        for x in (x0..x1).filter(|&x| is_plate(x)) {
            let o = hit[row + x - x0] as usize;
            let r = match run {
                Some((s, e, n, m)) if x - e <= gap => (s, x, n + 1, m + o),
                _ => (x, x, 1, o),
            };
            if r.3 > best.3 {
                best = r;
            }
            run = Some(r);
        }
        let (s, e, n, m) = best;
        if m >= line && e + 1 - s >= line && n * 100 >= (e + 1 - s) * PLATE_SHARE {
            out[row + s - x0..=row + e - x0].fill(true);
        }
    }
    out
}
