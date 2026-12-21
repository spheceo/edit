//! Detect caption lines geometrically. Require repeated light or coloured
//! ink with dark flanks, then group nearby strokes into rows. There is no
//! dependence on a language, OCR service, transcription or font.

use crate::{mask::Rect, Frame};
#[derive(Debug, Clone)]
pub(super) struct Row {
    pub rect: Rect,
    pub class: usize,
    pub hits: usize,
}
pub(super) fn color(f: &Frame, x: usize, y: usize) -> usize {
    let p = y * f.w + x;
    let c = y / 2 * f.w + (x & !1);
    let a = f.y[p];
    let u = i32::from(f.uv[c]) - 128;
    let v = i32::from(f.uv[c + 1]) - 128;
    if a > 157 && u.abs().max(v.abs()) < 26 {
        return 1;
    }
    if a < 40 || u.abs().max(v.abs()) < 32 {
        return 0;
    }
    if v.abs() > u.abs() {
        if v > 0 {
            2
        } else {
            3
        }
    } else if u > 0 {
        4
    } else {
        5
    }
}
pub(super) fn contrast(f: &Frame, x: usize, y: usize, mode: usize) -> bool {
    let d = (f.h / 230).max(2);
    let p = y * f.w + x;
    let dark = |j: usize| {
        if mode == 1 {
            return f.y[j] < 112 && f.y[p].saturating_sub(f.y[j]) > 62;
        }
        let c = y / 2 * f.w + ((j % f.w) & !1);
        if f.y[j] > 60 && f.y[j].saturating_add(80) > f.y[p] {
            // Purple lettering on neutral grey can be invisible in luma.
            // Require a strong chroma transition on BOTH sides of the stroke.
            let ink = y / 2 * f.w + (x & !1);
            return f.y[j].abs_diff(f.y[p]) <= 20
                && f.uv[c].abs_diff(128).max(f.uv[c + 1].abs_diff(128)) < 14
                && f.uv[ink]
                    .abs_diff(f.uv[c])
                    .max(f.uv[ink + 1].abs_diff(f.uv[c + 1]))
                    >= 56;
        }
        f.uv[c].abs_diff(128).max(f.uv[c + 1].abs_diff(128)) < 26
    };
    (1..=5).any(|i| dark(p - i * d)) && (1..=5).any(|i| dark(p + i * d))
}
pub(super) fn rows(
    f: &Frame,
    guide: Option<Rect>,
    exclude: &[Rect],
    other: Option<&Frame>,
) -> Vec<Row> {
    let (w, h) = (f.w, f.h);
    let margin = (h / 230).max(2) * 5;
    // Wide bars on T, E and similar letters bridge the vertical strokes
    // of a word. Count them for grouping, but keep the independent
    // horizontal contrast test for each line's identifying probes.
    let crossbar = |x, y| {
        let p = y * w + x;
        let d = margin / 5;
        y >= margin
            && y + margin < h
            && f.y[p] > 196
            && (1..=5).any(|i| f.y[p - i * d * w] < 112)
            && (1..=5).any(|i| f.y[p + i * d * w] < 112)
    };
    let (l, t, r, b) = guide.unwrap_or((margin, h / 4, w - margin, h - 2));
    let mut pts: [Vec<usize>; 6] = Default::default();
    let step = (h / 460).max(2);
    for y in (t..b).step_by(step) {
        for x in (l.max(margin)..r.min(w - margin)).step_by(step) {
            let c = color(f, x, y);
            // A moving white highlight can join two independent rows.
            // Group only the letters that stay bright in the next sample.
            if c == 1
                && other.is_some_and(|s| {
                    f.y[y * w + x].abs_diff(s.y[y * w + x]) > 24 || color(s, x, y) != 1
                })
            {
                continue;
            }
            if c != 0
                && (contrast(f, x, y, c) || (c == 1 && crossbar(x, y)))
                && !exclude
                    .iter()
                    .any(|&(l, t, r, b)| x >= l && x < r && y >= t && y < b)
            {
                pts[c].push(y * w + x);
            }
        }
    }
    let mut found = vec![];
    for (class, points) in pts.iter().enumerate().skip(1) {
        let mut i = 0;
        let mut band = 0;
        let mut prev = 0;
        let mut test = |points: &[usize]| {
            if points.len() < 32 {
                return;
            }
            let mut xs = points.to_vec();
            xs.sort_unstable_by_key(|j| *j % w);
            // A monospace caption can leave a space as wide as one letter
            // plus both bearings. Keep those words together before testing
            // whether the line, as a whole, is centred.
            let height = (points[points.len() - 1] / w - points[0] / w) + step;
            let space = (height * 3 / 2).clamp(h / 15, h / 10);
            for words in xs.chunk_by(|a, b| b % w - a % w < space) {
                let n = words.len();
                if n < 34 {
                    continue;
                }
                let mut ys = words.iter().map(|i| *i / w).collect::<Vec<_>>();
                ys.sort_unstable();
                let top = ys[n / 64];
                let bot = ys[n - 1 - n / 64] + 1;
                let height = bot - top;
                if height < (h / 64).max(4) || height > h / 9 {
                    continue;
                }
                let a = words[n / 75] % w;
                let z = words[n - 1 - n / 75] % w;
                let width = z - a + 1;
                if width < w / 24
                    || width < height * 2
                    || n * step * step * 20 < width * height
                    || n * step * step * 2 > width * height
                {
                    continue;
                }
                if guide.is_none()
                    && ((a + z).abs_diff(w) > w / 6 || a > w * 53 / 100 || z < w * 47 / 100)
                {
                    continue;
                }
                found.push(Row {
                    class,
                    rect: (a, top, z + 1, bot),
                    hits: n,
                });
            }
        };
        while i < points.len() {
            let y = points[i] / w;
            let end = i + points[i..].partition_point(|p| *p / w == y);
            if end - i >= (w / 500).max(3) {
                if y > prev + (h / 90).max(step + 1) {
                    let end = points[..i].partition_point(|p| *p / w <= prev);
                    if end > band {
                        test(&points[band..end]);
                    }
                    band = i;
                }
                prev = y;
            } else if prev == 0 {
                band = end;
            }
            i = end;
        }
        let end = points.partition_point(|p| *p / w <= prev);
        if end > band {
            test(&points[band..end]);
        }
    }
    found
}
