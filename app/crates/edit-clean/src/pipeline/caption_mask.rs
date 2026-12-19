//! Find outlined glyphs in loose caption boxes and keep opaque black redactions out of the fill.

use crate::mask::{grow, Rect};
use crate::Frame;

/// A bright or saturated glyph surrounded by a dark stroke stays distinguishable from the same
/// colour in the scene. Use the outlined clusters when enough of them agree, even when a sampled
/// detection box spans multiple lines and contains more background than text.
pub(super) fn outlined_glyphs(f: &Frame, (x0, y0, x1, y1): Rect) -> Option<Vec<bool>> {
    let (w, h) = (x1 - x0, y1 - y0);
    let min_height = (f.h / 180).max(3);
    let max_height = (f.h * 7 / 100).max(12);
    if h < min_height || w < min_height * 4 {
        return None;
    }
    let mut foreground = Vec::with_capacity(w * h);
    let mut outline = Vec::with_capacity(w * h);
    for y in y0..y1 {
        for x in x0..x1 {
            let luma = f.y[y * f.w + x];
            let uv = (y / 2) * f.w + (x & !1);
            let saturation = f.uv[uv].abs_diff(128).max(f.uv[uv + 1].abs_diff(128));
            foreground.push(luma >= 180 || (luma >= 45 && saturation >= 48));
            outline.push(luma <= 23 || (luma <= 36 && saturation <= 18));
        }
    }
    let outline = grow(&outline, w, h, (f.h / 270).max(1));
    let mut glyphs = vec![false; w * h];
    let mut visited = vec![false; w * h];
    let mut component = Vec::new();
    let (mut count, mut area) = (0, 0);
    for start in 0..foreground.len() {
        if visited[start] || !foreground[start] {
            continue;
        }
        component.clear();
        component.push(start);
        visited[start] = true;
        let (mut left, mut right, mut top, mut bottom) = (w, 0, h, 0);
        let (mut boundary, mut dark_boundary) = (0, 0);
        let mut next = 0;
        while let Some(&i) = component.get(next) {
            next += 1;
            let (x, y) = (i % w, i / w);
            left = left.min(x);
            right = right.max(x);
            top = top.min(y);
            bottom = bottom.max(y);
            let neighbors = [
                (x > 0).then(|| i - 1),
                (x + 1 < w).then_some(i + 1),
                (y > 0).then(|| i - w),
                (y + 1 < h).then_some(i + w),
            ];
            let mut edge = false;
            for neighbor in neighbors {
                match neighbor {
                    Some(j) if foreground[j] => {
                        if !visited[j] {
                            visited[j] = true;
                            component.push(j);
                        }
                    }
                    _ => edge = true,
                }
            }
            if edge {
                boundary += 1;
                dark_boundary += usize::from(outline[i]);
            }
        }
        let height = bottom + 1 - top;
        if (min_height..=max_height).contains(&height)
            && right + 1 - left <= max_height * 2
            && dark_boundary * 10 >= boundary * 9
        {
            count += 1;
            area += component.len();
            for &i in &component {
                glyphs[i] = true;
            }
        }
    }
    // One outlined object, or a few little highlights, is too little evidence to replace the
    // colour mask. Keep the usual path for captions without this heavy outline.
    if count < 4 || area * 100 < w * h * 3 {
        return None;
    }
    let mut ink = grow(&glyphs, w, h, (f.h / 270).max(1));
    let shadow = grow(&glyphs, w, h, (f.h / 108).max(3));
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            // The short expansion catches the antialiased fill. Reach further only for
            // the dark outline and shadow, so bright scene edges stay in the model's context.
            let i = row + x;
            ink[i] |= shadow[i] && f.y[(y0 + y) * f.w + x0 + x] <= 72;
        }
    }
    Some(ink)
}

/// A wide, neutral-black rectangle clipped by the bottom of the shot, with a straight top edge.
/// A source censor like this can run right through a loose manual removal box. Require both
/// sides inside the frame and a steep change in coverage at the top, which rules out letterbox
/// bars, irregular dark scenery and caption plates up in the picture.
pub(super) fn bottom_censor(f: &Frame) -> Option<Rect> {
    let (w, h) = (f.w, f.h);
    let black = |x: usize, y: usize| {
        let uv = (y / 2) * w + (x & !1);
        f.y[y * w + x] <= 23 && f.uv[uv].abs_diff(128) <= 8 && f.uv[uv + 1].abs_diff(128) <= 8
    };
    let y = h.checked_sub(2)?;
    let mut best = (0, 0);
    let mut start = 0;
    for x in 0..=w {
        if x < w && black(x, y) {
            continue;
        }
        if start > 0 && x < w && x - start > best.1 - best.0 {
            best = (start, x);
        }
        start = x + 1;
    }
    let (x0, x1) = best;
    if x1 - x0 < (w / 8).max(16) {
        return None;
    }
    let sample_black = |y| (x0..x1).step_by(4).filter(|&x| black(x, y)).count();
    let samples = (x1 - x0).div_ceil(4);
    let top = (h * 2 / 3..y)
        .rev()
        .find(|&row| sample_black(row) * 10 < samples * 9)?
        + 1;
    let edge = (h / 270).max(2);
    if h - top < (h / 90).max(6) || sample_black(top.saturating_sub(edge)) * 4 >= samples * 3 {
        return None;
    }
    // Include the compressed edge, on whole chroma pixels.
    Some((
        x0.saturating_sub(edge) & !1,
        top.saturating_sub(edge) & !1,
        (x1 + edge + 1).min(w) & !1,
        h,
    ))
}
