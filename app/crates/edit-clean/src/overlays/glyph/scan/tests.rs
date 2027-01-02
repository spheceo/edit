use super::*;
use crate::Time;

#[test]
fn packed_thresholds_match_scalar_color_for_every_byte() {
    for start in (0..256).step_by(64) {
        let y: [u8; 64] = std::array::from_fn(|i| (i + start) as u8);
        for base in 0..=255u8 {
            // Reverse alternate rows to exercise either chroma component.
            let uv: [u8; 64] = std::array::from_fn(|i| {
                if i % 2 == 0 {
                    base
                } else {
                    base.wrapping_add(i as u8)
                }
            });
            let masks = Block::new(&y, &uv);
            for i in 0..64 {
                let delta = uv[i & !1].abs_diff(128).max(uv[i | 1].abs_diff(128));
                let bit = |word: u64| word & (1u64 << i) != 0;
                assert_eq!(bit(masks.neutral), delta < 26);
                assert_eq!(bit(masks.dark), y[i] < 112);
                assert_eq!(bit(masks.white), y[i] > 157 && delta < 26);
                assert_eq!(bit(masks.bright), y[i] > 196 && delta < 26);
                assert_eq!(bit(masks.colored), y[i] >= 40 && delta >= 32);
            }
        }
    }
}

#[test]
fn flanks_cross_block_edges_at_every_tested_offset() {
    for d in 2..=12 {
        for x in 64..128 {
            for a in 1..=5 {
                for b in 1..=5 {
                    let mut blocks = [0; 3];
                    for i in [x - a * d, x + b * d] {
                        blocks[i / 64] |= 1u64 << (i % 64);
                    }
                    let [l, c, r] = blocks;
                    assert_ne!(flanks(l, c, r, d) & (1u64 << (x % 64)), 0);
                }
            }
        }
    }
}

#[test]
fn pruning_preserves_eligible_pixels_and_their_visit_order() {
    let mut seed = 3u32;
    let mut plane = |n| {
        (0..n)
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed >> 24) as u8
            })
            .collect()
    };
    for (w, h) in [
        (126, 90),
        (128, 180),
        (192, 460),
        (1278, 720),
        (1280, 720),
        (1920, 1080),
        (640, 1440),
    ] {
        let f = Frame {
            w,
            h,
            y: plane(w * h),
            uv: plane(w * h / 2),
            pts: Time { value: 0, scale: 1 },
        };
        let d = (h / 230).max(2);
        let step = (h / 460).max(2);
        let margin = d * 5;
        for xs in [
            margin..w - margin,
            margin + 1..w - margin - 3,
            margin..margin + 7,
            margin..w / 2,
        ] {
            let ys = 3..(h - 1).min(74);
            let accept = |x, y| {
                let c = super::super::color(&f, x, y);
                c != 0 && (super::super::contrast(&f, x, y, c) || (c == 1 && f.y[y * w + x] > 196))
            };
            let mut actual = vec![];
            visit(&f, xs.clone(), ys.clone(), step, |x, y| {
                assert!(xs.contains(&x) && ys.contains(&y));
                if accept(x, y) {
                    actual.push((x, y));
                }
            });
            let mut expected = vec![];
            for y in ys.step_by(step) {
                for x in xs.clone().step_by(step) {
                    if accept(x, y) {
                        expected.push((x, y));
                    }
                }
            }
            assert_eq!(actual, expected);
        }
    }
}
