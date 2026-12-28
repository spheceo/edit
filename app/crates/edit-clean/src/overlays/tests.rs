//! A controlled moving background gives a known clean pixel value and
//! explicit cut/clock boundaries. No network access, models or video fixtures.

use super::*;
use crate::Time;

fn frame(at: i64, value: u8) -> Frame {
    Frame {
        w: 640,
        h: 360,
        y: vec![value; 640 * 360],
        uv: vec![128; 640 * 180],
        pts: Time {
            value: at,
            scale: 6,
        },
    }
}
fn paint(f: &mut Frame, (l, t, r, b): Rect, [value, u, v]: [u8; 3]) {
    for y in t..b {
        f.y[y * f.w + l..y * f.w + r].fill(value);
        for x in (l..r).step_by(2) {
            let p = y / 2 * f.w + (x & !1);
            f.uv[p] = u;
            f.uv[p + 1] = v;
        }
    }
}
fn frames() -> Vec<Frame> {
    (0..18).map(|i| frame(i, 66 + 7 * i as u8)).collect()
}
fn stripes(f: &mut Frame, ink: [u8; 3]) {
    for x in (46..126).step_by(10) {
        paint(f, (x, 260, x + 4, 302), ink);
    }
    paint(f, (46, 260, 120, 264), ink);
}
fn caption(f: &mut Frame, x0: usize, x1: usize, top: usize, ink: [u8; 3]) {
    for x in (x0..x1).step_by(14) {
        paint(f, (x - 2, top - 2, x + 6, top + 24), [20, 128, 128]);
        paint(f, (x, top, x + 4, top + 22), ink);
    }
}
fn fit(
    reference: Option<&[Frame]>,
    shot: &[Frame],
    duration: f64,
    options: &Options,
) -> Result<Plan, String> {
    Plan::fit(reference, shot, duration, options, &Default::default())
}
fn unchanged(plan: &mut Plan, f: &Frame) {
    let mut copy = f.clone();
    plan.apply(&mut copy).unwrap();
    assert_eq!(copy.y.iter().zip(&f.y).filter(|(a, b)| a != b).count(), 0);
    assert_eq!(copy.uv.iter().zip(&f.uv).filter(|(a, b)| a != b).count(), 0);
}

#[test]
fn never_learn_a_still_sign_or_apply_a_publisher_mask_after_a_cut() {
    let mut shot = frames();
    for f in &mut shot {
        stripes(f, [225, 128, 128]);
    }
    let still = vec![shot[0].clone(); 18];
    let mut known = fit(None, &still, 3., &Options::default()).unwrap();
    assert!(known.regions.is_empty());
    unchanged(&mut known, &still[2]);
    let mut plan = fit(None, &shot, 3., &Options::default()).unwrap();
    assert_eq!(plan.regions.len(), 1);
    assert_eq!(plan.regions[0].method, "strokes");
    unchanged(&mut plan, &frame(6, 117));
    let mut cleaned = shot[6].clone();
    plan.apply(&mut cleaned).unwrap();
    assert_eq!(cleaned.y[280 * 640 + 46], 108);
    assert!(cleaned.y.iter().all(|v| *v == 108));
}

#[test]
fn a_cut_to_credits_does_not_change_the_ink_or_erase_the_titles() {
    let mut reference = frames();
    for f in &mut reference {
        stripes(f, [225, 128, 128]);
    }
    let mut shot = reference.clone();
    for (i, f) in shot.iter_mut().enumerate().skip(6) {
        *f = frame(i as i64, 34);
        caption(f, 134, 506, 280, [225, 128, 128]);
    }
    let mut plan = fit(Some(&reference), &shot, 3., &Options::default()).unwrap();
    assert_eq!(plan.regions.len(), 1);
    assert_eq!(plan.regions[0].method, "strokes");
    let mut first = shot[0].clone();
    plan.apply(&mut first).unwrap();
    assert_eq!(first.y[280 * 640 + 46], 66);
    unchanged(&mut plan, &shot[6]);
}

#[test]
fn a_logo_hint_leaves_the_automatic_removal_on_around_it() {
    let mut shot = frames();
    for f in &mut shot {
        stripes(f, [225, 128, 128]);
    }
    let hint = Guide {
        kind: Target::Logo,
        bounds: [0.06, 0.7, 0.21, 0.86],
        start: 1.,
        end: 2.,
    };
    let opts = Options {
        guides: vec![hint],
        ..Options::default()
    };
    let mut plan = fit(None, &shot, 3., &opts).unwrap();
    let found = plan.regions.iter().map(|r| (r.guide, r.span));
    assert_eq!(
        found.collect::<Vec<_>>(),
        [(None, [0., 3.]), (Some(0), [1., 2.])]
    );
    for f in &shot {
        let mut clean = f.clone();
        plan.apply(&mut clean).unwrap();
        assert_eq!(clean.y[281 * 640 + 46], f.y[0]);
    }
}

#[test]
fn inverse_blend_keeps_the_light_change_through_the_glyph() {
    let mut shot = frames();
    for f in &mut shot {
        let bright = (0.7 * f.y[0] as f32 + 0.3 * 235.).round() as u8;
        stripes(f, [bright, 128, 128]);
    }
    let mut plan = fit(None, &shot, 3., &Options::default()).unwrap();
    assert_eq!(plan.regions[0].method, "inverse-blend");
    for i in [1, 8, 16] {
        let mut f = shot[i].clone();
        plan.apply(&mut f).unwrap();
        assert!(f.y[281 * 640 + 47].abs_diff(f.y[0]) < 10);
        assert_eq!(f.y[281 * 640 + 480], f.y[0]);
    }
    unchanged(&mut plan, &frame(4, 85));
}

#[test]
fn coloured_letters_are_traced_again_and_do_not_authorize_erasing_a_similar_coat() {
    let refs = frames();
    let mut shot = refs.clone();
    for f in &mut shot[2..12] {
        caption(f, 160, 480, 272, [193, 40, 155]);
    }
    let mut plan = fit(Some(&refs), &shot, 3., &Options::default()).unwrap();
    assert_eq!(plan.regions[0].method, "tracked-ink");
    let mut shifted = refs[5].clone();
    caption(&mut shifted, 172, 464, 278, [193, 40, 155]);
    plan.apply(&mut shifted).unwrap();
    assert!(shifted.y[287 * 640 + 174].abs_diff(101) < 4);
    assert_eq!(shifted.uv[143 * 640 + 174], 128);
    let mut coat = refs[7].clone();
    paint(&mut coat, (112, 255, 306, 306), [193, 40, 155]);
    unchanged(&mut plan, &coat);
    unchanged(&mut plan, &refs[12]);
}

#[test]
fn a_blue_caption_on_blue_footage_only_seeds_the_lettering() {
    let refs = frames();
    let mut shot = refs.clone();
    for f in &mut shot[2..12] {
        caption(f, 260, 380, 272, [79, 171, 89]);
    }
    let mut plan = fit(Some(&refs), &shot, 3., &Options::default()).unwrap();
    assert_eq!(plan.regions[0].method, "tracked-ink");
    let mut f = shot[4].clone();
    paint(&mut f, (10, 246, 244, 314), [92, 153, 105]);
    let before = f.clone();
    plan.apply(&mut f).unwrap();
    assert!(f.y[282 * 640 + 262].abs_diff(94) < 4);
    for y in 246..314 {
        let row = y * 640..y * 640 + 248;
        assert_eq!(f.y[row.clone()], before.y[row]);
    }
}

#[test]
fn outlined_white_letters_are_complete_strokes_even_with_long_crossbars() {
    let refs = frames();
    let mut shot = refs.clone();
    for f in &mut shot[2..12] {
        // A row of bold outlined T and E shapes. The horizontal bars
        // are wider than the distance between contrast probes.
        for x in (146..496).step_by(36) {
            let mut strokes = vec![(x, 270, x + 26, 274)];
            if x % 72 == 2 {
                strokes.push((x + 10, 270, x + 16, 294));
            } else {
                strokes.extend([
                    (x, 270, x + 5, 294),
                    (x, 280, x + 21, 284),
                    (x, 290, x + 26, 294),
                ]);
            }
            for &(l, t, r, b) in &strokes {
                paint(f, (l - 2, t - 2, r + 2, b + 2), [17, 128, 128]);
            }
            for rect in strokes {
                paint(f, rect, [235, 128, 128]);
            }
        }
    }
    let hint = Guide {
        kind: Target::Subtitle,
        bounds: [0.18, 0.72, 0.82, 0.86],
        start: 2. / 6.,
        end: 2.,
    };
    for guides in [vec![], vec![hint]] {
        let found = 1 + guides.len();
        let options = Options {
            guides,
            ..Options::default()
        };
        let mut plan = fit(Some(&refs), &shot, 3., &options).unwrap();
        assert_eq!(plan.regions.len(), found);
        let line = &plan.regions[0];
        assert_eq!(line.method, "strokes");
        assert_eq!(line.bounds, (146, 270, 496, 294));
        unchanged(&mut plan, &shot[1]);
        unchanged(&mut plan, &shot[12]);
        for (f, clean) in shot[2..12].iter().zip(&refs[2..12]) {
            let mut copy = f.clone();
            plan.apply(&mut copy).unwrap();
            assert!(copy.y.iter().all(|p| p.abs_diff(clean.y[0]) < 4));
        }
    }
}

#[test]
fn a_reflection_below_the_first_word_does_not_hide_a_real_opaque_plate() {
    let refs = frames();
    let mut shot = refs.clone();
    for f in &mut shot[2..12] {
        paint(f, (158, 266, 482, 300), [19, 128, 128]);
        caption(f, 168, 472, 272, [235, 128, 128]);
        paint(f, (136, 294, 143, 305), [23, 128, 128]);
        paint(f, (138, 296, 141, 303), [235, 128, 128]);
    }
    let mut plan = fit(Some(&refs), &shot, 3., &Options::default()).unwrap();
    let line = plan.regions.iter().find(|r| r.kind == "subtitle").unwrap();
    assert_eq!(line.method, "opaque-plate");
    assert_eq!(line.bounds, (158, 266, 482, 300));
    let mut f = shot[7].clone();
    plan.apply(&mut f).unwrap();
    assert_eq!(f.y[298 * f.w + 139], 235);
    assert!(f.y[280 * f.w + 170].abs_diff(refs[7].y[0]) < 4);
}

#[test]
fn inverse_plate_keeps_photometry_and_does_not_paint_through_a_bright_cut() {
    let refs = frames();
    let mut shot = refs.clone();
    for f in &mut shot[2..12] {
        let dark = (f.y[0] - 16) / 2 + 16;
        paint(f, (150, 264, 486, 300), [dark, 128, 128]);
        caption(f, 160, 480, 272, [231, 128, 128]);
    }
    let mut plan = fit(Some(&refs), &shot, 3., &Options::default()).unwrap();
    assert_eq!(plan.regions[0].method, "inverse-plate");
    let mut f = shot[7].clone();
    plan.apply(&mut f).unwrap();
    assert!(f.y[279 * 640 + 162].abs_diff(115) < 7);
    let mut blank = frame(12, 201);
    paint(&mut blank, (120, 260, 280, 312), [192, 132, 121]);
    unchanged(&mut plan, &blank);
}

#[test]
fn camera_header_is_preserved_and_the_clock_opt_in_leaves_the_id_and_badge() {
    let mut shot = frames();
    for f in &mut shot {
        paint(f, (318, 2, 636, 56), [31, 128, 128]);
        for x in (360..568).step_by(6) {
            let shift = if x > 534 && f.pts.value % 2 != 0 {
                2
            } else {
                0
            };
            paint(f, (x + shift, 12, x + shift + 2, 22), [235, 128, 128]);
            paint(f, (x, 32, x + 2, 42), [235, 128, 128]);
        }
        paint(f, (582, 12, 606, 36), [210, 32, 143]);
        stripes(f, [225, 128, 128]);
    }
    let mut def = fit(None, &shot, 3., &Options::default()).unwrap();
    let mut opt = fit(
        None,
        &shot,
        3.,
        &Options {
            remove_timestamp: true,
            ..Options::default()
        },
    )
    .unwrap();
    for original in shot.iter().take(2) {
        let mut f = original.clone();
        def.apply(&mut f).unwrap();
        assert!(
            f.y[..60 * 640] == original.y[..60 * 640]
                && f.uv[..30 * 640] == original.uv[..30 * 640]
        );
        opt.apply(&mut f).unwrap();
        assert_eq!(f.y[15 * 640 + 360], 31);
        assert_eq!(f.y[35 * 640 + 360], 235);
        assert_eq!(f.uv[10 * 640 + 582], 32);
    }
}

#[test]
fn the_camera_number_next_to_a_ticking_clock_is_a_separate_field() {
    let mut shot = frames();
    for f in &mut shot {
        paint(f, (318, 2, 636, 56), [31, 128, 128]);
        for x in (338..514).step_by(6).chain((540..626).step_by(6)) {
            let shift = usize::from((492..514).contains(&x) && f.pts.value % 2 != 0) * 2;
            paint(f, (x + shift, 12, x + shift + 2, 22), [235, 128, 128]);
        }
    }
    let opt = Options {
        remove_timestamp: true,
        ..Options::default()
    };
    let mut plan = fit(None, &shot, 3., &opt).unwrap();
    let mut f = shot[1].clone();
    plan.apply(&mut f).unwrap();
    assert_eq!(f.y[15 * 640 + 338], 31);
    assert_eq!(f.y[15 * 640 + 540], 235);
}

#[test]
fn a_caption_across_a_bottom_camera_readout_is_not_one_large_publisher_mark() {
    let mut shot = frames();
    for f in &mut shot {
        paint(f, (404, 332, 640, 360), [31, 128, 128]);
        for x in (448..626).step_by(5) {
            paint(f, (x, 344, x + 2, 352), [235, 128, 128]);
        }
    }
    let camera = clock::Camera::find(&shot, false);
    assert!(camera.includes_readout((385, 322, 636, 359)));
    assert!(!camera.includes_readout((466, 289, 610, 324)));
    assert!(!camera.includes_readout((411, 296, 505, 355)));
}

#[test]
fn a_cut_can_interrupt_a_ticking_banner_and_change_the_camera_id() {
    let mut shot = frames();
    for (n, f) in shot.iter_mut().enumerate() {
        paint(f, (318, 2, 636, 56), [31, 128, 128]);
        if n == 4 || n == 5 {
            continue;
        }
        // A narrow space, then a new device on the second shot.
        for x in (338..514).step_by(6).chain((524..626).step_by(6)) {
            let moving = (498..514).contains(&x) && n % 2 != 0;
            let new_id = x >= 524 && n >= 6;
            let at = x + usize::from(moving || new_id) * 2;
            paint(f, (at, 12, at + 2, 22), [235, 128, 128]);
        }
    }
    let opt = Options {
        remove_timestamp: true,
        ..Options::default()
    };
    let mut plan = fit(None, &shot, 3., &opt).unwrap();
    let mut after = shot[7].clone();
    plan.apply(&mut after).unwrap();
    assert_eq!(after.y[15 * 640 + 338], 31);
    assert_eq!(after.y[15 * 640 + 526], 235);
    let mut blank = shot[4].clone();
    // An unrelated flash underneath a missing banner stays intact.
    paint(&mut blank, (349, 11, 356, 23), [231, 128, 128]);
    let original = blank.y[..60 * 640].to_vec();
    plan.apply(&mut blank).unwrap();
    assert_eq!(blank.y[..60 * 640], original);
}

#[test]
fn reject_invalid_media_or_guides_including_attempts_to_change_the_camera_stamp() {
    let mut frames = frames();
    let opts = Options::default();
    assert!(fit(None, &[], 3., &opts).is_err());
    let mut plan = fit(None, &frames, 3., &opts).unwrap();
    let bad = |g: Guide| {
        assert!(Options {
            guides: vec![g],
            ..Options::default()
        }
        .validate(3.)
        .is_err())
    };
    let g = Guide {
        kind: Target::Logo,
        bounds: [0.12, 0.7, 0.21, 0.84],
        start: 0.,
        end: 1.,
    };
    for bounds in [
        [0.65, 0.94, 1., 0.99],
        [0., 0.35, 1., 0.93],
        [0.2, 0.8, 0.1, 0.9],
        [f64::NAN, 0.5, 0.1, 0.6],
    ] {
        bad(Guide {
            bounds,
            ..g.clone()
        });
    }
    bad(Guide {
        end: 3.2,
        ..g.clone()
    });
    bad(Guide {
        start: 2.,
        ..g.clone()
    });
    assert!(Options {
        guides: vec![g; 9],
        ..Options::default()
    }
    .validate(3.)
    .is_err());
    assert!(serde_json::from_str::<Guide>(
        r#"{"kind":"logo","bounds":[0,0.6,1,0.7],"start":0,"end":2,"removeTimestamp":true}"#
    )
    .is_err());
    frames[0].uv.pop();
    assert!(plan.apply(&mut frames[0]).is_err());
    assert!(fit(None, &frames, 3., &opts).is_err());
}

#[test]
fn a_timed_offcentre_translation_can_coexist_with_the_regular_line() {
    let refs = frames();
    let mut shot = refs.clone();
    for f in &mut shot {
        caption(f, 160, 480, 282, [193, 40, 155]);
        caption(f, 20, 178, 184, [193, 40, 155]);
    }
    let guide = Guide {
        kind: Target::Subtitle,
        bounds: [0.01, 0.45, 0.31, 0.62],
        start: 1.,
        end: 2.,
    };
    let opts = Options {
        guides: vec![guide],
        ..Options::default()
    };
    let mut plan = fit(Some(&refs), &shot, 3., &opts).unwrap();
    assert_eq!(plan.regions.len(), 2);
    for i in [4, 6, 10, 12, 14] {
        let mut f = shot[i].clone();
        plan.apply(&mut f).unwrap();
        assert!(f.y[292 * 640 + 162].abs_diff(refs[i].y[0]) < 5);
        if (6..12).contains(&i) {
            assert!(f.y[190 * 640 + 22].abs_diff(refs[i].y[0]) < 5);
        } else {
            assert_eq!(f.y[190 * 640 + 22], 193);
        }
    }
}

#[test]
fn dense_logo_fill_stays_within_the_mask_and_never_imports_an_unrelated_scene() {
    let mut frames = frames();
    for f in &mut frames {
        paint(f, (44, 236, 126, 306), [47, 184, 91]);
        stripes(f, [225, 128, 128]);
    }
    let mut plan = fit(None, &frames, 3., &Options::default()).unwrap();
    let block = plan
        .regions
        .iter()
        .find(|r| r.method == "motion-fill")
        .unwrap();
    let (l, t, r, b) = block.bounds;
    let mut f = frames[7].clone();
    let mut other = f.clone();
    plan.clone().apply(&mut other).unwrap();
    plan.apply(&mut f).unwrap();
    assert!(f.y == other.y && f.uv == other.uv);
    assert!(f.y[248 * 640 + 88].abs_diff(115) < 5);
    for (p, (&a, &z)) in frames[7].y.iter().zip(f.y.iter()).enumerate() {
        let (x, y) = (p % 640, p / 640);
        if a != z {
            assert!(x + 1 >= l && x <= r && y + 1 >= t && y <= b);
        }
    }
}

#[test]
fn distorted_noisy_and_edge_touching_guides_never_index_out_of_bounds() {
    for (w, h) in [(96, 96), (322, 242), (1280, 720), (96, 1200)] {
        let samples = (0..6)
            .map(|i| Frame {
                w,
                h,
                pts: Time { value: i, scale: 3 },
                y: vec![55 + i as u8 * 22; w * h],
                uv: vec![128; w * h / 2],
            })
            .collect::<Vec<_>>();
        let mut plan = fit(None, &samples, 2., &Options::default()).unwrap();
        unchanged(&mut plan, &samples[0]);
        let opts = Options {
            guides: vec![Guide {
                kind: Target::Subtitle,
                bounds: [0.82, 0.76, 1., 1.],
                start: 0.,
                end: 1.,
            }],
            ..Options::default()
        };
        assert!(fit(None, &samples, 2., &opts).is_err());
        for kind in [Target::Subtitle, Target::Logo] {
            let opts = Options {
                guides: vec![Guide {
                    kind,
                    bounds: [0., 0., 0.4, 0.2],
                    start: 0.,
                    end: 1.,
                }],
                ..Options::default()
            };
            assert!(fit(None, &samples, 2., &opts).is_err());
            let mut plan =
                Plan::fit_window(None, &samples, 2., &opts, &Default::default()).unwrap();
            unchanged(&mut plan, &samples[0]);
        }
    }
}

// A date and a unit number in small white letters, the seconds ticking.
fn stamp(f: &mut Frame) {
    for x in (430..620).step_by(6) {
        let shift = if x > 590 && f.pts.value % 2 != 0 {
            2
        } else {
            0
        };
        paint(f, (x + shift - 2, 10, x + shift + 4, 24), [31, 128, 128]);
        paint(f, (x + shift, 12, x + shift + 2, 22), [235, 128, 128]);
    }
}

fn top_guide(bounds: [f64; 4]) -> Options {
    Options {
        guides: vec![Guide {
            kind: Target::Subtitle,
            bounds,
            start: 1.,
            end: 2.,
        }],
        ..Options::default()
    }
}

/// #224: "Watermark removal blocks top strip even when no camera stamp is there".
#[test]
fn a_guide_removes_a_popup_at_the_top_and_leaves_the_camera_line_beside_it() {
    let mut clean = frames();
    clean.iter_mut().for_each(stamp);
    let mut shot = clean.clone();
    for f in &mut shot[6..12] {
        caption(f, 172, 404, 34, [193, 40, 155]);
    }
    // A single off-centre pop-up still needs a guide.
    let mut automatic = fit(Some(&clean), &shot, 3., &Options::default()).unwrap();
    unchanged(&mut automatic, &shot[8]);

    let opts = top_guide([0.25, 0.08, 0.65, 0.19]);
    for strict in [true, false] {
        let mut plan = if strict {
            fit(Some(&clean), &shot, 3., &opts).unwrap()
        } else {
            let reference = Reference::new(&clean[..]);
            Plan::fit_window(Some(&reference), &shot, 3., &opts, &Default::default()).unwrap()
        };
        for i in 7..11 {
            let mut f = shot[i].clone();
            plan.apply(&mut f).unwrap();
            assert!(
                f.y[44 * 640 + 174].abs_diff(clean[i].y[44 * 640 + 174]) < 5,
                "sample {i}"
            );
            for y in 0..30 {
                let row = y * 640 + 424..(y + 1) * 640;
                assert_eq!(f.y[row.clone()], clean[i].y[row], "sample {i}");
            }
        }
        unchanged(&mut plan, &shot[2]);
        unchanged(&mut plan, &shot[14]);
    }
}

/// The same issue's tag: "Actual case footage", there from start to end, its shadow below it and
/// the camera's clock on the other side. The letters are twice the clock's.
#[test]
fn a_guide_removes_a_publishers_tag_and_its_shadow_beside_a_ticking_clock() {
    let mut clean = frames();
    clean.iter_mut().for_each(stamp);
    let mut shot = clean.clone();
    for f in &mut shot {
        for d in (0..9).rev() {
            let dark = (usize::from(f.y[300 * 640]) * (d + 4) / 13) as u8;
            for x in (40..240).step_by(14) {
                paint(f, (x, 20, x + 6, 40 + d), [dark, 128, 128]);
            }
        }
        caption(f, 40, 240, 16, [235, 128, 128]);
    }
    for kind in [Target::Subtitle, Target::Logo] {
        let mut opts = top_guide([0.02, 0.02, 0.42, 0.14]);
        opts.guides[0].kind = kind;
        opts.guides[0].start = 0.;
        opts.guides[0].end = 3.;
        let mut plan = fit(Some(&shot), &shot, 3., &opts).unwrap();
        let mut f = shot[8].clone();
        plan.apply(&mut f).unwrap();
        for (p, (a, b)) in f.y.iter().zip(&clean[8].y).enumerate() {
            assert!(
                a.abs_diff(*b) < 8,
                "{kind:?} {} {}: {a} {b}",
                p % 640,
                p / 640
            );
            assert!(
                p / 640 > 30 || p % 640 < 424 || a == b,
                "{kind:?} touched the clock"
            );
        }
    }
}

#[test]
fn a_guide_over_a_camera_line_is_refused_or_left_out_of_that_window() {
    let mut shot = frames();
    shot.iter_mut().for_each(stamp);
    let reference = shot.clone();
    let opts = top_guide([0.6, 0., 1., 0.12]);
    for refs in [None, Some(&reference[..])] {
        let refused = fit(refs, &shot, 3., &opts).err().unwrap();
        assert!(refused.contains("Guide 1"), "{refused}");
    }
    let refs = Reference::new(&reference[..]);
    let mut plan = Plan::fit_window(Some(&refs), &shot, 3., &opts, &Default::default()).unwrap();
    for f in &shot {
        unchanged(&mut plan, f);
    }
}

#[test]
fn a_guided_caption_leaves_the_automatic_removal_on_around_it() {
    let refs = frames();
    let mut shot = refs.clone();
    for f in &mut shot {
        caption(f, 160, 480, 272, [193, 40, 155]);
    }
    let opts = Options {
        guides: vec![Guide {
            kind: Target::Subtitle,
            bounds: [0.2, 0.7, 0.8, 0.85],
            start: 1.,
            end: 2.,
        }],
        ..Options::default()
    };
    let mut plan = fit(Some(&refs), &shot, 3., &opts).unwrap();
    assert_eq!(plan.regions.len(), 2);
    for (f, clean) in shot.iter().zip(&refs) {
        let mut copy = f.clone();
        plan.apply(&mut copy).unwrap();
        assert!(copy.y[285 * 640 + 162].abs_diff(clean.y[0]) < 5);
    }
}

#[test]
fn never_expand_a_too_short_or_ambiguous_logo_guide() {
    let mut shot = frames();
    for f in &mut shot {
        stripes(f, [225, 128, 128]);
    }
    let hint = Guide {
        kind: Target::Logo,
        bounds: [0.06, 0.7, 0.21, 0.86],
        start: 1.,
        end: 2.,
    };
    for guides in [
        vec![Guide {
            start: 0.01,
            end: 0.03,
            ..hint.clone()
        }],
        vec![hint.clone(), hint],
    ] {
        let opts = Options {
            guides,
            ..Options::default()
        };
        assert!(fit(None, &shot, 3., &opts).is_err());
    }
}

#[test]
fn the_motion_window_is_bounded_and_drains_in_order_even_on_short_inputs() {
    let mut shot = frames();
    for f in &mut shot {
        paint(f, (44, 236, 126, 306), [47, 184, 91]);
        stripes(f, [225, 128, 128]);
    }
    let mut plan = fit(None, &shot, 3., &Options::default()).unwrap();
    for count in [3, 18] {
        let mut window = plan.window(30., 0.);
        assert_eq!(window.radius, 7);
        let mut output = Vec::new();
        for mut frame in shot.iter().take(count).cloned() {
            frame.pts.scale = 30;
            window.push(frame).unwrap();
            if let Some(picture) = window.pop(false) {
                output.push(picture);
            }
        }
        assert_eq!(output.len(), count.saturating_sub(7));
        while let Some(picture) = window.pop(true) {
            output.push(picture);
        }
        assert_eq!(output.len(), count);
        for (i, p) in output.into_iter().enumerate() {
            assert_eq!(p.nearby.len(), (i + 8).min(count) - i.saturating_sub(7));
            let clean = plan.repair(p).unwrap();
            assert_eq!(clean.pts.value, i as i64);
            assert_eq!(clean.y[0], shot[i].y[0]);
        }
    }
}

#[test]
fn a_hidden_moving_pattern_is_recovered_from_visible_neighbours() {
    let rect = (244, 174, 336, 266);
    let mut shot = frames();
    for (i, f) in shot.iter_mut().enumerate() {
        for (p, v) in f.y.iter_mut().enumerate() {
            let x = (p % 640) as f32 + 16. * i as f32;
            let y = (p / 640) as f32;
            *v = (105.
                + 34. * (x * 0.08 + y * 0.02).sin()
                + 24. * (x * 0.021 - y * 0.055).cos()
                + 15. * (x * 0.157 + y * 0.1).cos()) as u8;
        }
    }
    let truth = shot[8].clone();
    for f in &mut shot {
        paint(f, rect, [105, 128, 128]);
    }
    let mut target = shot[8].clone();
    let error = |f: &Frame| {
        f.y.iter()
            .zip(&truth.y)
            .map(|(&a, &b)| a.abs_diff(b) as u64)
            .sum::<u64>()
    };
    let before = error(&target);
    motion::Motion::new(&shot, rect).apply(&mut target, &[], |_, _| true);
    let after = error(&target);
    assert!(after * 5 < before * 4, "{after} vs {before}");
}

#[test]
fn a_plate_later_in_a_recording_is_filled_as_well_as_one_at_its_start() {
    let mut plain = frames();
    let mut shot = plain.clone();
    for (i, f) in shot.iter_mut().enumerate() {
        for (p, v) in f.y.iter_mut().enumerate() {
            let x = (p % 640) as f32 + 16. * i as f32;
            let y = (p / 640) as f32;
            *v = (105. + 34. * (x * 0.08 + y * 0.02).sin() + 24. * (x * 0.021 - y * 0.055).cos())
                as u8;
        }
    }
    for f in plain.iter_mut().chain(&mut shot) {
        paint(f, (44, 236, 126, 306), [47, 184, 91]);
        stripes(f, [225, 128, 128]);
    }
    let ask = crate::RemoveOptions::default();
    let fill = |start: f64| {
        let mut plan = fit(None, &plain, 3., &Options::default()).unwrap();
        // The scene behind the plate moves, so what its neighbours show is what fills it.
        plan.motion = plan.motion.map(|m| motion::Motion::new(&shot, m.rect));
        assert!(plan.motion.is_some());
        let mut found = vec![];
        crate::detect::record(&mut found, &plan, start, [start, start + 3.]);
        let (selected, methods) = ask.resolve(&found, (640, 360)).unwrap();
        let searches = crate::Searches::new(&ask, &selected, start, start + 3.);
        let mut repair = crate::Repair::new(
            start,
            start + 3.,
            &plan.regions,
            &searches,
            &selected,
            &methods,
            &[],
            ask.smooth,
        );
        let mut window = plan.window(6. / 0.23, start);
        for f in &shot {
            let mut f = f.clone();
            f.pts = Time {
                value: ((start + f.pts.seconds()) * 1_000_000.).round() as i64,
                scale: 1_000_000,
            };
            if window.pending.len() > window.radius {
                break;
            }
            window.push(f).unwrap();
        }
        let picture = window.pop(true).unwrap();
        assert_eq!(picture.nearby.len(), window.radius + 1);
        let out = plan.repair_selected(picture, &mut repair).unwrap();
        assert!(repair.stats.math > 0, "{:?}", repair.stats);
        out
    };
    let (first, later) = (fill(0.), fill(20.));
    assert!(first.y != shot[0].y);
    assert!(first.y == later.y && first.uv == later.uv);
}

#[test]
fn a_long_caption_on_a_standalone_excerpt_is_not_a_fixed_logo() {
    let mut shot = frames();
    for f in &mut shot[0..13] {
        caption(f, 160, 480, 272, [193, 40, 155]);
    }
    let mut plan = fit(None, &shot, 3., &Options::default()).unwrap();
    assert_eq!(plan.regions.len(), 1);
    assert_eq!(plan.regions[0].kind, "subtitle");
    let mut f = shot[6].clone();
    plan.apply(&mut f).unwrap();
    assert!(f.y[286 * 640 + 162].abs_diff(108) < 5);
    unchanged(&mut plan, &shot[15]);
}

#[test]
fn a_repeated_edge_that_moves_with_the_scene_is_not_locked_to_the_screen() {
    let mut shot = frames();
    for (i, f) in shot.iter_mut().enumerate() {
        let dx = 2 * (i % 3);
        for x in (48..144).step_by(16) {
            paint(f, (x + dx, 244, x + dx + 8, 302), [235, 128, 128]);
        }
    }
    let mut plan = fit(None, &shot, 3., &Options::default()).unwrap();
    assert!(plan.regions.is_empty(), "{:?}", plan.regions);
    unchanged(&mut plan, &shot[7]);
}

#[test]
fn edges_repeated_in_the_same_place_with_opposite_contrast_do_not_form_one_logo() {
    let mut shot = frames();
    for f in &mut shot {
        let shade = if f.pts.value % 6 == 5 { 18 } else { 235 };
        stripes(f, [shade, 128, 128]);
    }
    let mut plan = fit(None, &shot, 3., &Options::default()).unwrap();
    assert!(plan.regions.is_empty());
    unchanged(&mut plan, &shot[4]);
}

#[test]
fn a_dim_moving_surface_can_anchor_a_coloured_mark_but_a_static_or_bright_one_cannot() {
    // A passing flashlight on the same dark surface. A fitted tint should
    // leave both the dark background and the moving patch of light visible.
    let shots: Vec<_> = (0..30)
        .map(|i| {
            let mut f = frame(i, 35);
            let lit = i % 3 == 0;
            if lit {
                paint(&mut f, (208, 222, 278, 268), [75, 128, 128]);
            }
            for x in (170..322).step_by(10) {
                let surface = f.y[242 * 640 + x];
                let y = (surface as f32 * 0.70 + 65.) as u8;
                paint(&mut f, (x, 226, x + 6, 264), [y, 155, 145]);
            }
            f
        })
        .collect();
    let rect = (164, 222, 334, 268);
    let mut layer = alpha::Layer::on_shadows(&shots, rect).unwrap();
    let mut lit = shots[0].clone();
    let mut dark = shots[1].clone();
    layer.apply(&mut lit);
    layer.apply(&mut dark);
    let p = 244 * 640 + 242;
    assert!(dark.y[p].abs_diff(35) < 5, "{}", dark.y[p]);
    assert!(lit.y[p].abs_diff(75) < 8, "{}", lit.y[p]);
    assert!(dark.uv[122 * 640 + 242].abs_diff(128) < 4);
    let still = vec![shots[0].clone(); 30];
    let mut p = fit(None, &still, 5., &Options::default()).unwrap();
    unchanged(&mut p, &still[0]);
    let bright = vec![frame(0, 195); 30];
    assert!(alpha::Layer::on_shadows(&bright, rect).is_none());
}

#[test]
fn verification_never_reports_a_logo_found_only_beyond_the_cut() {
    let mut marked = frames();
    for f in &mut marked {
        stripes(f, [225, 128, 128]);
    }
    let mut sequence = marked.clone();
    for (i, f) in sequence.iter_mut().enumerate().take(12).skip(6) {
        *f = frame(i as i64, 92);
    }
    let source = Reference::new(marked.as_slice());
    let plan = Plan::fit_window(
        Some(&source),
        &sequence,
        3.,
        &Options::default(),
        &Default::default(),
    )
    .unwrap();
    let mut detections = vec![];
    crate::detect::record(&mut detections, &plan, 20., [21., 21.8]);
    assert!(detections.is_empty());
    crate::detect::record(&mut detections, &plan, 20., [20., 23.]);
    assert_eq!(detections.len(), 1);
    let spans = &detections[0].spans;
    assert_eq!(spans.len(), 2);
    assert_eq!(spans[0].start, 20.);
    assert!((20.8..21.).contains(&spans[0].end));
    assert!((21.8..22.).contains(&spans[1].start));
    assert_eq!(spans[1].end, 23.);
}

#[test]
fn recording_windows_out_of_order_keeps_earlier_and_disjoint_appearances() {
    let mut plan = Plan::empty((640, 360));
    let mut detected = vec![];
    plan.regions.push(Region {
        kind: "logo",
        method: "strokes",
        bounds: (24, 260, 136, 308),
        span: [0., 10.],
        guide: None,
    });
    for t in [80., 0., 10.] {
        crate::detect::record(&mut detected, &plan, t, [t, t + 10.]);
    }
    assert_eq!(detected.len(), 1);
    let spans = &detected[0].spans;
    assert_eq!(spans.len(), 2);
    assert_eq!((spans[0].start, spans[0].end), (80., 90.));
    assert_eq!((spans[1].start, spans[1].end), (0., 20.));
}

#[test]
fn a_timed_search_in_a_later_window_only_repairs_source_frames_in_the_guide() {
    let mut samples = frames();
    for f in &mut samples {
        caption(f, 160, 480, 272, [193, 40, 155]);
    }
    let ask = crate::RemoveOptions {
        guides: vec![Guide {
            kind: Target::Subtitle,
            bounds: [0.2, 0.7, 0.8, 0.85],
            start: 121.,
            end: 122.,
        }],
        only: vec!["boxes".into()],
        ..Default::default()
    };
    let (selected, methods) = ask.resolve(&[], (640, 360)).unwrap();
    let searches = crate::Searches::new(&ask, &selected, 120., 123.);
    let mut plan =
        Plan::fit_window(None, &samples, 3., &searches.options, &Default::default()).unwrap();
    let mut repair = crate::Repair::new(
        120.,
        123.,
        &plan.regions,
        &searches,
        &selected,
        &methods,
        &[],
        ask.smooth,
    );
    for (i, original) in samples.into_iter().enumerate() {
        let mut frame = original.clone();
        frame.pts.value += 720;
        let expected_pts = frame.pts.value;
        let out = plan
            .repair_selected(
                Picture {
                    frame,
                    nearby: vec![],
                },
                &mut repair,
            )
            .unwrap();
        assert_eq!(out.pts.value, expected_pts);
        if (6..12).contains(&i) {
            assert!(out.y[285 * 640 + 162].abs_diff(original.y[0]) < 6);
        } else {
            assert!(out.y == original.y && out.uv == original.uv);
        }
    }
    assert!(repair.stats.found.verified.contains(&1));
    assert_eq!(repair.stats.math, 6);
}

#[test]
fn explicit_boxes_can_reach_the_left_corner_but_never_the_camera_clock() {
    let mut frame = frame(0, 51);
    paint(&mut frame, (22, 18, 50, 34), [222, 141, 143]);
    paint(&mut frame, (474, 18, 502, 34), [222, 141, 143]);
    let mut plan = Plan::empty((frame.w, frame.h));
    let ask = crate::RemoveOptions {
        method: crate::Method::Smooth,
        custom_regions: [20., 472.]
            .map(|l| crate::CustomRegion {
                bbox: [l, 16., l + 32., 38.],
                start: None,
                end: None,
                method: None,
                id: None,
                subs: false,
                track: false,
            })
            .to_vec(),
        ..Default::default()
    };
    let (selected, methods) = ask.resolve(&[], (640, 360)).unwrap();
    let searches = crate::Searches::new(&ask, &selected, 0., 3.);
    let mut repair = crate::Repair::new(
        0.,
        3.,
        &plan.regions,
        &searches,
        &selected,
        &methods,
        &[],
        ask.smooth,
    );
    let out = plan
        .repair_selected(
            Picture {
                frame,
                nearby: vec![],
            },
            &mut repair,
        )
        .unwrap();
    assert!(out.y[26 * 640 + 33] < 100);
    assert_eq!(out.y[26 * 640 + 482], 222);
    assert_eq!(out.uv[13 * 640 + 482], 141);
}

#[test]
fn reusing_source_evidence_does_not_reuse_the_shots_decision() {
    let mut marked = frames();
    for f in &mut marked {
        stripes(f, [225, 128, 128]);
    }
    let source = Reference::new(marked.as_slice());
    let first = Plan::fit_window(
        Some(&source),
        &marked,
        3.,
        &Options::default(),
        &Default::default(),
    )
    .unwrap();
    assert!(first.regions.iter().any(|r| r.kind == "logo"));
    let plain = frames();
    let mut cut = Plan::fit_window(
        Some(&source),
        &plain,
        3.,
        &Options::default(),
        &Default::default(),
    )
    .unwrap();
    assert!(cut.regions.is_empty());
    unchanged(&mut cut, &plain[4]);
    let mut resumed = Plan::fit_window(
        Some(&source),
        &marked,
        3.,
        &Options::default(),
        &Default::default(),
    )
    .unwrap();
    let mut preview = fit(Some(&marked), &marked, 3., &Options::default()).unwrap();
    for original in &marked {
        let mut a = original.clone();
        let mut b = original.clone();
        resumed.apply(&mut a).unwrap();
        preview.apply(&mut b).unwrap();
        assert!(a.y == b.y && a.uv == b.uv);
    }
}

#[test]
fn a_change_in_opacity_keeps_the_same_logo_but_a_separate_review_span() {
    let mut plan = Plan::empty((640, 360));
    plan.regions.push(Region {
        kind: "logo",
        method: "motion-fill",
        bounds: (10, 215, 115, 320),
        span: [0., 1.],
        guide: None,
    });
    let mut detections = vec![];
    crate::detect::record(&mut detections, &plan, 0., [0., 1.]);
    plan.regions[0].method = "strokes";
    crate::detect::record(&mut detections, &plan, 1., [1., 2.]);
    assert_eq!(detections.len(), 1);
    let spans = &detections[0].spans;
    assert_eq!(spans.len(), 2);
    assert!(spans[0].opaque);
    assert!(!spans[1].opaque);
}

#[test]
fn a_slate_without_the_logo_cannot_cut_holes_in_its_white_strokes() {
    let mut shot = frames();
    for f in &mut shot {
        stripes(f, [108, 190, 68]);
        paint(f, (74, 248, 98, 261), [234, 128, 128]);
    }
    // In the source-wide sample a grey end slate resembles the coloured
    // stroke's luma but has none of the taller, white part of the same mark.
    let mut reference = shot.clone();
    for (i, f) in reference.iter_mut().enumerate().skip(14) {
        *f = frame(i as i64, 108);
    }
    let mut plan = fit(Some(&reference), &shot, 3., &Options::default()).unwrap();
    assert_eq!(plan.regions[0].method, "strokes");
    let mut cleaned = shot[8].clone();
    plan.apply(&mut cleaned).unwrap();
    assert_eq!(cleaned.y[251 * 640 + 86], 122);
    unchanged(&mut plan, &reference[16]);
}

fn faint_header(moving: bool) -> Vec<Frame> {
    (0..30)
        .map(|i| {
            let y = 55 + ((i * 11) % 100) as u8;
            let mut f = frame(i, y);
            let left = 360 + if moving { 2 * i as usize } else { 0 };
            let pale = y + ((235 - y) as f32 * 0.12).round() as u8;
            for x in (left..left + 104).step_by(8) {
                paint(&mut f, (x, 26, x + 4, 40), [y + 2, 128, 137]);
                paint(&mut f, (x, 60, x + 4, 78), [pale, 128, 128]);
            }
            caption(&mut f, 540, 624, 6, [230, 128, 128]);
            f
        })
        .collect()
}

#[test]
fn faint_moving_ink_on_an_obscured_header_never_erases_a_visible_clock() {
    let shot = faint_header(true);
    let mut plan = fit(None, &shot, 5., &Options::default()).unwrap();
    assert!(plan.faint.is_some());
    for (i, source) in shot.iter().enumerate() {
        let mut cleaned = source.clone();
        plan.apply(&mut cleaned).unwrap();
        let p = 68 * 640 + 360 + 2 * i + 2;
        assert!(cleaned.y[p].abs_diff(source.y[0]) <= 2, "sample {i}");
        for y in 0..100 {
            let clock = y * 640 + 530..(y + 1) * 640;
            assert_eq!(cleaned.y[clock.clone()], source.y[clock]);
        }
    }
    unchanged(&mut plan, &frame(7, 94));
    // A cut to a similar line pattern without the coloured word.
    let mut monochrome = shot[7].clone();
    monochrome.uv.fill(128);
    unchanged(&mut plan, &monochrome);
    let mut visible = shot[7].clone();
    caption(&mut visible, 394, 498, 22, [235, 128, 128]);
    unchanged(&mut plan, &visible);
    let mut chroma = shot[7].clone();
    let value = chroma.y[0];
    paint(&mut chroma, (396, 32, 400, 38), [value, 128, 212]);
    unchanged(&mut plan, &chroma);
}

#[test]
fn faint_stationary_header_is_protected() {
    let shot = faint_header(false);
    assert!(faint::Track::fit(&shot, 5., &mut vec![]).is_none());
}

#[test]
fn a_timed_second_line_over_dark_footage_keeps_its_own_strokes() {
    let make = |moving| {
        (0..24)
            .map(|i| {
                let mut f = frame(i, if moving { 27 + (i % 3) as u8 * 5 } else { 27 });
                if (4..18).contains(&i) {
                    caption(&mut f, 172, 468, 240, [235, 128, 128]);
                    caption(&mut f, 140, 500, 274, [235, 128, 128]);
                }
                f
            })
            .collect::<Vec<_>>()
    };
    let shot = make(true);
    let mut plan = fit(None, &shot, 4., &Options::default()).unwrap();
    assert_eq!(plan.regions.len(), 1);
    assert_eq!(plan.regions[0].kind, "subtitle");
    unchanged(&mut plan, &shot[3]);
    unchanged(&mut plan, &shot[18]);
    for src in &shot[4..18] {
        let mut f = src.clone();
        plan.apply(&mut f).unwrap();
        assert!(f.y.iter().all(|p| p.abs_diff(f.y[0]) < 4));
    }
    // The same words appearing on a static black slate may be credits.
    let still = make(false);
    let mut plan = fit(None, &still, 4., &Options::default()).unwrap();
    unchanged(&mut plan, &still[10]);
    // If the camera repeats a picture on both transition frames, the
    // next sample inside the caption still sees the background moving.
    let mut duplicate = make(true);
    for (off, on) in [(3, 4), (18, 17)] {
        let level = duplicate[on].y[0];
        duplicate[off].y.fill(level);
    }
    let mut plan = fit(None, &duplicate, 4., &Options::default()).unwrap();
    assert_eq!(plan.regions.len(), 1);
    assert_eq!(plan.regions[0].kind, "subtitle");
    unchanged(&mut plan, &duplicate[3]);
    unchanged(&mut plan, &duplicate[18]);
}

#[test]
fn a_quiet_night_scene_can_reveal_a_neutral_mark_without_learning_a_static_sign() {
    let mut shot = (0..30)
        .map(|i| {
            let mut f = frame(i, 25 + (i % 5) as u8 * 4);
            let ink = 105 + f.y[0] / 2;
            stripes(&mut f, [ink, 128, 128]);
            f
        })
        .collect::<Vec<_>>();
    let mut plan = fit(None, &shot, 5., &Options::default()).unwrap();
    assert_eq!(plan.regions.len(), 1);
    assert_eq!(plan.regions[0].kind, "logo");
    for original in &shot {
        let mut f = original.clone();
        plan.apply(&mut f).unwrap();
        assert!(f.y.iter().all(|p| p.abs_diff(f.y[0]) < 4));
    }
    let still = shot[0].clone();
    shot.fill(still.clone());
    let mut plan = fit(None, &shot, 5., &Options::default()).unwrap();
    unchanged(&mut plan, &still);
}

#[test]
fn dense_ink_next_to_a_fixed_light_does_not_include_the_light() {
    let mut shot = frames();
    for f in &mut shot {
        paint(f, (80, 166, 86, 250), [224, 128, 128]);
        stripes(f, [223, 128, 128]);
    }
    let mut plan = fit(None, &shot, 3., &Options::default()).unwrap();
    assert_eq!(plan.regions.len(), 1);
    assert_eq!(plan.regions[0].kind, "logo");
    let mut f = shot[4].clone();
    plan.apply(&mut f).unwrap();
    assert_eq!(f.y[200 * 640 + 82], 224);
    assert!(f.y[280 * 640 + 47].abs_diff(f.y[0]) < 4);
}

#[test]
fn partial_transmission_recovers_moving_detail_but_opaque_ink_does_not() {
    // A pinstripe passes right through the centre of each glyph. Its phase
    // is unrelated to the boundary of the box. The brush alone loses it.
    let mut clean = Vec::new();
    let mut marks = Vec::new();
    let mut solid = Vec::new();
    let ink = (260..300)
        .flat_map(|y| {
            (46..126)
                .filter(|x| (x - 46) % 10 < 4)
                .map(move |x| y * 640 + x)
        })
        .collect::<Vec<_>>();
    let patch = patch::Patch::new((640, 360), &patch::expand(&ink, (640, 360), 3, 3)).unwrap();
    for i in 0..36 {
        let mut f = frame(i, 40);
        for x in 26..146 {
            let bright = (x + i as usize) % 12 < 6;
            paint(
                &mut f,
                (x, 240, x + 1, 320),
                [if bright { 150 } else { 50 }, 128, 128],
            );
        }
        clean.push(f.clone());
        for &p in &ink {
            f.y[p] = 176 + f.y[p] / 4;
        }
        marks.push(f.clone());
        for &p in &ink {
            f.y[p] = 235;
        }
        solid.push(f);
    }
    assert!(detail::Detail::fit(&solid, &patch).is_none());
    let mut layer = detail::Detail::fit(&marks, &patch).unwrap();
    let mut patch = patch;
    let mut before = 0u64;
    let mut after = 0u64;
    for (mut f, truth) in marks.into_iter().zip(clean) {
        layer.prepare(&f);
        patch.apply(&mut f).unwrap();
        let error = |f: &Frame| {
            ink.iter()
                .map(|&p| u64::from(f.y[p].abs_diff(truth.y[p])))
                .sum::<u64>()
        };
        before += error(&f);
        layer.apply(&mut f, &patch);
        after += error(&f);
        assert_eq!(f.y[271 * 640 + 155], truth.y[271 * 640 + 155]);
    }
    assert!(after * 2 < before, "{before} -> {after}");
}

#[test]
fn suppress_dark_plate_ringing_only_inside_the_four_measured_edges() {
    let p = plate::Plate {
        rect: (180, 258, 460, 300),
        transmit: 0.16,
    };
    let mut f = frame(1, 56);
    for y in 240..320 {
        for x in 160..480 {
            let base = if x < 320 { 56 } else { 188 };
            f.y[y * 640 + x] = if (x + y) % 2 == 0 { base + 6 } else { base - 6 };
        }
    }
    let before = f.clone();
    p.stabilize(&mut f);
    for y in 240..320 {
        for x in 160..480 {
            let i = y * 640 + x;
            if !(180..460).contains(&x) || !(258..300).contains(&y) {
                assert_eq!(f.y[i], before.y[i]);
            } else if (319..=320).contains(&x) {
                assert!(f.y[i].abs_diff(before.y[i]) < 4);
            } else {
                assert!(f.y[i].abs_diff(if x < 320 { 56 } else { 188 }) < 4);
            }
        }
    }
}

#[test]
fn four_agreeing_edges_allow_inverting_a_dark_caption_plate() {
    let orig = frames();
    let mut shot = orig.clone();
    for f in &mut shot[2..12] {
        let dark = (16. + (f.y[0] - 16) as f32 * 0.16).round() as u8;
        paint(f, (150, 264, 486, 300), [dark, 128, 128]);
        caption(f, 160, 480, 272, [231, 128, 128]);
    }
    let mut plan = fit(Some(&orig), &shot, 3., &Options::default()).unwrap();
    assert_eq!(plan.regions[0].method, "inverse-plate");
    let mut sample = shot[9].clone();
    plan.apply(&mut sample).unwrap();
    assert!(sample.y[272 * 640 + 164].abs_diff(orig[9].y[0]) < 10);
    unchanged(&mut plan, &shot[13]);
}

#[test]
fn a_corner_logo_can_recur_in_a_minority_of_cases_but_a_single_local_sign_is_safe() {
    let shot = (0..30)
        .map(|i| {
            let mut f = frame(i, 50 + (i % 9) as u8 * 13);
            stripes(&mut f, [227, 128, 128]);
            f
        })
        .collect::<Vec<_>>();
    for repeat in [true, false] {
        let refs = (0..60)
            .map(|i| {
                let mut f = frame(i, 64 + (i % 10) as u8 * 11);
                let visible = if repeat {
                    i % 5 == 1
                } else {
                    (20..32).contains(&i)
                };
                if visible {
                    stripes(&mut f, [227, 128, 128]);
                }
                f
            })
            .collect::<Vec<_>>();
        let mut plan = fit(Some(&refs), &shot, 5., &Options::default()).unwrap();
        if repeat {
            assert_eq!(plan.regions.len(), 1);
            assert_eq!(plan.regions[0].kind, "logo");
            let mut f = shot[10].clone();
            plan.apply(&mut f).unwrap();
            assert!(f.y[280 * 640 + 48].abs_diff(f.y[0]) < 4);
            unchanged(&mut plan, &frame(11, 125));

            // A production scan reads across both cuts. The reference
            // still establishes recurrence, the extra unmarked frames
            // must not defeat or expand the repair.
            let mut padded = shot.clone();
            for i in [0, 1, 28, 29] {
                padded[i] = frame(i as i64, 72);
            }
            let mut plan = fit(Some(&refs), &padded, 5., &Options::default()).unwrap();
            let marks = plan.measured_regions().collect::<Vec<_>>();
            assert_eq!(marks.len(), 1);
            assert_eq!(marks[0].kind, "logo");
            assert!(marks[0].span[0] > 0. && marks[0].span[1] < 5.);
            unchanged(&mut plan, &padded[1]);
            unchanged(&mut plan, &padded[28]);
            for i in [2, 27] {
                let mut f = padded[i].clone();
                plan.apply(&mut f).unwrap();
                assert!(f.y[280 * 640 + 48].abs_diff(f.y[0]) < 4);
            }
        } else {
            assert!(plan.regions.is_empty());
            unchanged(&mut plan, &shot[10]);
        }
    }
}

/// Every frame of `seconds` at 30 fps, over blocks that drift under the lettering.
fn drifting(seconds: f64) -> Vec<Frame> {
    (0..(seconds * 30.) as usize)
        .map(|i| {
            let mut f = frame(i as i64, 0);
            f.pts.scale = 30;
            for (p, y) in f.y.iter_mut().enumerate() {
                let (x, row) = (p % 640 + i, p / 640);
                *y = 60 + ((x / 40 * 7 + row / 40 * 11) % 9 * 8) as u8;
            }
            f
        })
        .collect()
}

/// "HEH HEH" in white, outlined, as strong as `share`.
fn words(f: &mut Frame, x: usize, y: usize, share: f64) {
    let mut strokes = Vec::new();
    for (i, x) in (x..).step_by(30).enumerate().take(8) {
        strokes.extend([(x, y, x + 6, y + 26), (x + 14, y, x + 20, y + 26)]);
        strokes.push((x, y + 10, x + 20, y + 15));
        if i % 2 == 1 {
            strokes.extend([(x, y, x + 20, y + 5), (x, y + 21, x + 20, y + 26)]);
        }
    }
    for (grow, ink) in [(2, 16.), (0, 236.)] {
        for &(l, t, r, b) in &strokes {
            for y in t - grow..b + grow {
                for p in &mut f.y[y * 640 + l - grow..y * 640 + r + grow] {
                    *p = (f64::from(*p) * (1. - share) + ink * share).round() as u8;
                }
            }
        }
    }
}

/// The plan of one window as it's really made: six samples a second, and a look at every frame.
fn dense(all: &[Frame], options: &Options) -> Plan {
    let mut scan = Scan::new((640, 360), 30.);
    all.iter().for_each(|f| scan.push(f.clone()));
    let shot = all.iter().skip(2).step_by(5).cloned().collect::<Vec<_>>();
    let seconds = all.len() as f64 / 30.;
    Plan::fit_window(None, &shot, seconds, options, &scan.finish()).unwrap()
}

/// The frames that still show the words: their ink is nowhere else in the picture.
fn left(plan: &mut Plan, shown: &[Frame]) -> Vec<usize> {
    let ink = |f: &Frame| f.y.iter().filter(|y| !(48..=136).contains(*y)).count();
    let left = shown.iter().map(|f| {
        let mut f = f.clone();
        plan.apply(&mut f).unwrap();
        ink(&f) > 20
    });
    let left = left.collect::<Vec<_>>();
    (0..shown.len()).filter(|&i| left[i]).collect()
}

/// #235: pop-ups between two samples, and the ends of a fade. A single frame of lettering nobody can read, and it's
/// as likely the scene's own: it stays.
#[test]
fn a_caption_of_a_few_frames_goes_and_so_do_the_ends_of_a_fade() {
    let mut shown = drifting(4.);
    words(&mut shown[33], 206, 240, 1.);
    for f in &mut shown[63..66] {
        words(f, 200, 200, 1.);
    }
    for (i, f) in shown.iter_mut().enumerate().take(106).skip(80) {
        let share = (i.min(185 - i) - 79) as f64 / 4.;
        words(f, 200, 270, share.min(1.));
    }
    let mut plan = dense(&shown, &Options::default());
    assert_eq!(left(&mut plan, &shown), [33]);
    for i in [32, 33, 34, 62, 66, 76, 110] {
        unchanged(&mut plan, &shown[i]);
    }
}

#[test]
fn lettering_of_the_scene_and_a_blinking_light_are_left_alone() {
    // A sign the camera pans past, and a lamp in one place.
    let mut shown = drifting(4.);
    for (i, f) in shown.iter_mut().enumerate() {
        if i < 60 {
            words(f, 300 - 4 * i, 240, 1.);
        } else if i / 8 % 2 == 0 {
            words(f, 200, 200, 1.);
        }
    }
    let mut scan = Scan::new((640, 360), 30.);
    shown.iter().for_each(|f| scan.push(f.clone()));
    let found = scan.finish().0;
    assert!(!found.is_empty() && found.iter().all(|f| !f.proven));
}

/// #236: the guide was a little short at both ends, and a third one stood in between.
#[test]
fn a_guide_takes_a_line_to_its_own_first_and_last_frames() {
    let mut shown = drifting(4.);
    // The same words three times: nothing but a guide says they're a caption.
    for at in [20, 50, 80] {
        for f in &mut shown[at..at + 4] {
            words(f, 60, 200, 1.);
        }
    }
    let guide = |start, end| Guide {
        kind: Target::Subtitle,
        bounds: [0.05, 0.5, 0.55, 0.68],
        start,
        end,
    };
    let mut options = Options::default();
    let none = left(&mut dense(&shown, &options), &shown);
    assert_eq!(none.len(), 12);
    options.guides = vec![guide(51. / 30., 53. / 30.)];
    let mut plan = dense(&shown, &options);
    assert_eq!(left(&mut plan, &shown), [20, 21, 22, 23, 80, 81, 82, 83]);
}

/// Changing captions just below the date can share the colour of a fixed
/// camera badge. Both chroma and luma must survive outside the lettering.
#[test]
fn a_changing_caption_above_the_picture_leaves_the_camera_clock_id_and_badge() {
    let mut originals = frames();
    let ink = [215, 28, 146];
    for f in &mut originals {
        stamp(f);
        paint(f, (546, 24, 606, 54), ink);
        for x in (430..538).step_by(6) {
            paint(f, (x, 24, x + 2, 32), [235, 128, 128]);
        }
        caption(f, 162, 478, 264, [192, 40, 155]);
    }
    let mut shot = originals.clone();
    for f in &mut shot[2..9] {
        caption(f, 168, 472, 44, ink);
    }
    for f in &mut shot[9..16] {
        caption(f, 222, 418, 44, ink);
    }
    for reference in [None, Some(originals.as_slice())] {
        let mut plan = fit(reference, &shot, 3., &Options::default()).unwrap();
        for (i, orig) in shot.iter().enumerate() {
            let mut out = orig.clone();
            plan.apply(&mut out).unwrap();
            if (2..16).contains(&i) {
                let x = if i < 9 { 170 } else { 224 };
                assert!(
                    out.y[52 * 640 + x].abs_diff(originals[i].y[52 * 640 + x]) < 6,
                    "frame {i}"
                );
            }
            for y in 0..80 {
                for x in 0..640 {
                    if (2..16).contains(&i) && (150..494).contains(&x) && (28..80).contains(&y) {
                        continue;
                    }
                    let p = y * 640 + x;
                    assert_eq!(out.y[p], orig.y[p], "frame {i} at {x},{y}");
                    let p = y / 2 * 640 + x;
                    assert_eq!(out.uv[p], orig.uv[p], "chroma at {x},{y}");
                }
            }
            assert!(
                out.y[274 * 640 + 164].abs_diff(orig.y[0]) < 6,
                "lower line {i}"
            );
        }
    }
}

#[test]
fn keep_one_steady_line_and_a_clock_in_the_middle_even_if_the_seconds_change() {
    for ink in [[235, 128, 128], [216, 32, 146]] {
        let mut shot = frames();
        for f in &mut shot {
            caption(f, 156, 480, 14, ink);
            if f.pts.value % 2 == 0 {
                paint(f, (444, 10, 490, 40), [32, 128, 128]);
            }
        }
        let mut plan = fit(None, &shot, 3., &Options::default()).unwrap();
        for f in &shot {
            unchanged(&mut plan, f);
        }
    }
}

#[test]
fn a_short_white_caption_without_a_clock_is_removed_in_the_render_window_only_while_visible() {
    let clean = frames();
    let refs = Reference::new(clean.as_slice());
    let mut shot = clean.clone();
    for f in &mut shot[4..13] {
        caption(f, 156, 480, 20, [235, 128, 128]);
    }
    let mut plan = Plan::fit_window(
        Some(&refs),
        &shot,
        3.,
        &Options::default(),
        &Default::default(),
    )
    .unwrap();
    for (i, orig) in shot.iter().enumerate() {
        let mut out = orig.clone();
        plan.apply(&mut out).unwrap();
        if (4..13).contains(&i) {
            assert!(
                out.y[28 * 640 + 158].abs_diff(clean[i].y[0]) < 6,
                "frame {i}"
            );
        } else {
            unchanged(&mut plan, orig);
        }
    }
}
