//! Verify individual letters against the source. A fragment at one end
//! of a caption can survive both a full-line detector and a comparison
//! averaged over the whole detection box. Check small groups of strokes
//! in the frames already sampled for review. No extra video pass.

/// RGB24 on adoption and RGBA on the verification sheet. Look for a
/// compact group of bright ridges still outlined on both sides at the
/// same pixels, with strokes in both directions. A lone edge or a uniform
/// white surface is insufficient.
pub(super) fn retained<const C: usize>(
    original: &[u8],
    cleaned: &[u8],
    (w, h): (usize, usize),
    [l, t, r, b]: [f64; 4],
) -> bool {
    let radius = (h / 66).clamp(3, 32);
    let len = w.saturating_mul(h).saturating_mul(C);
    if !matches!(C, 3 | 4)
        || w <= 2 * radius
        || h <= 2 * radius
        || original.len() < len
        || cleaned.len() < len
    {
        return false;
    }
    let (mut l, mut r) = ((l.floor() as usize).min(w), (r.ceil() as usize).min(w));
    let (t, b) = (
        (t.floor() as usize).max(radius),
        (b.ceil() as usize).min(h - radius),
    );
    if l >= r || t >= b {
        return false;
    }
    // An earlier scan could start the backing inside the first word.
    // For near-centred lines check the missing end, too.
    if (l + r).abs_diff(w) <= ((r - l) / 4).min(w / 8) {
        (l, r) = (l.min(w - r), r.max(w - l));
    }
    l = l.saturating_sub(radius).max(radius);
    r = (r + radius).min(w - radius);
    if l >= r {
        return false;
    }
    let side = (h / 24).max(8);
    let stride = (r - l).div_ceil(side);
    // For each tile count ridges in the original, then how many of each
    // orientation also survive the clean. Ignore mild codec noise.
    let mut counts = vec![[0usize; 3]; stride * (b - t).div_ceil(side)];
    let rgb = |frame: &[u8], p: usize| frame.get(p..)?.first_chunk::<3>().copied();
    let peak = |[r, g, b]: [u8; 3]| r.max(g).max(b);
    let ridges = |frame: &[u8], p: usize| {
        let axis = |offset| {
            let dark = |i| rgb(frame, i).is_some_and(|pixel| peak(pixel) < 128);
            (1..=radius).any(|d| dark(p - d * offset)) && (1..=radius).any(|d| dark(p + d * offset))
        };
        [axis(C), axis(w * C)]
    };
    for y in t..b {
        for x in l..r {
            let p = (y * w + x) * C;
            let Some(before) = rgb(original, p).filter(|c| peak(*c) >= 191) else {
                continue;
            };
            let [across, down] = ridges(original, p);
            if !across && !down {
                continue;
            }
            let Some(cell) = counts.get_mut((y - t) / side * stride + (x - l) / side) else {
                continue;
            };
            cell[0] += 1;
            let Some(after) = rgb(cleaned, p).filter(|c| peak(*c) >= 178) else {
                continue;
            };
            if before
                .into_iter()
                .zip(after)
                .any(|(a, b)| a.abs_diff(b) > 40)
            {
                continue;
            }
            let [after_x, after_y] = ridges(cleaned, p);
            cell[1] += usize::from(across && after_x);
            cell[2] += usize::from(down && after_y);
        }
    }
    counts.iter().any(|&[all, x, y]| {
        x.min(y) * 60 >= side * side && (x + y) * 10 >= side * side && (x + y) * 3 >= all
    })
}

#[cfg(test)]
#[allow(clippy::indexing_slicing)]
mod tests {
    use super::retained;

    fn outline(line: &mut [u8], x: usize) {
        for y in 413..437 {
            for j in 0..21 {
                let p = 4 * (960 * y + x + j);
                // Left/right and top/bottom strokes of a block letter.
                let white = (3..18).contains(&j)
                    && (416..434).contains(&y)
                    && (!(7..14).contains(&j) || !(420..430).contains(&y));
                line[p..p + 3].fill(if white { 235 } else { 16 });
            }
        }
    }

    #[test]
    fn a_partial_first_word_is_visible_outside_a_misplaced_backing() {
        let blank = vec![150; 960 * 540 * 4];
        let mut before = blank.clone();
        for x in (264..685).step_by(25) {
            outline(&mut before, x);
        }
        let check =
            |after: &[u8]| retained::<4>(&before, after, (960, 540), [325., 411., 695., 441.]);
        let mut partial = blank.clone();
        outline(&mut partial, 264);
        outline(&mut partial, 289);
        assert!(check(&partial));
        assert!(check(&before));
        assert!(!check(&blank));
        assert!(!check(&blank[..8]));
        assert!(!retained::<4>(
            &before,
            &partial,
            (960, 540),
            [326., 65., 695., 95.]
        ));
    }

    #[test]
    fn an_unchanged_highlight_is_not_a_word() {
        let mut frame = vec![32; 640 * 360 * 3];
        for y in 298..303 {
            let p = (640 * y + 160) * 3;
            frame[p..p + 320 * 3].fill(243);
        }
        assert!(!retained::<3>(
            &frame,
            &frame,
            (640, 360),
            [150., 290., 490., 310.]
        ));
    }
}
