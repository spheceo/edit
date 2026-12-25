//! What the cleaner finds and leaves, measured on made-up footage (Dec 5, #92 #68 #69 #80): a
//! textured scene that pans, with text, see-through watermarks and camera stamps drawn on it
//! where we know they are. Each test is one complaint from a review, put as numbers: what a
//! detection covers, how far a fill is from the scene behind the mark.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]

use edit_clean::{
    detect,
    overlays::{Options, Plan},
    Detection, Frame, Kind, Method, PipelineStats, RemoveOptions, Repair, Searches, Time,
};
type Rect = (usize, usize, usize, usize);

// ---- made-up footage -------------------------------------------------------------------------

fn hash(mut v: u64) -> u64 {
    v ^= v >> 33;
    v = v.wrapping_mul(0xff51_afd7_ed55_8ccd);
    v ^= v >> 33;
    v = v.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    v ^ (v >> 33)
}

fn lattice(seed: u64, x: i64, y: i64) -> f32 {
    let h =
        hash(seed ^ (x as u64).wrapping_mul(0x9e37_79b9) ^ (y as u64).wrapping_mul(0x85eb_ca6b));
    (h % 1000) as f32 / 1000.0
}

/// Smooth value noise with a cell of `cell` px.
fn noise(seed: u64, x: f32, y: f32, cell: f32) -> f32 {
    let (fx, fy) = (x / cell, y / cell);
    let (x0, y0) = (fx.floor() as i64, fy.floor() as i64);
    let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
    let (sx, sy) = (tx * tx * (3.0 - 2.0 * tx), ty * ty * (3.0 - 2.0 * ty));
    let a = lattice(seed, x0, y0) * (1.0 - sx) + lattice(seed, x0 + 1, y0) * sx;
    let b = lattice(seed, x0, y0 + 1) * (1.0 - sx) + lattice(seed, x0 + 1, y0 + 1) * sx;
    a * (1.0 - sy) + b * sy
}

/// A busy outdoor-like scene (luma 30..220 and some colour), panned by (`dx`, `dy`).
fn scene(w: usize, h: usize, seed: u64, dx: f32, dy: f32, t: f64) -> Frame {
    let mut y = vec![0u8; w * h];
    for py in 0..h {
        for px in 0..w {
            let (x, yy) = (px as f32 + dx, py as f32 + dy);
            let v = 0.55 * noise(seed, x, yy, 48.0)
                + 0.3 * noise(seed + 1, x, yy, 12.0)
                + 0.15 * noise(seed + 2, x, yy, 4.0);
            y[py * w + px] = (30.0 + v * 190.0) as u8;
        }
    }
    let mut uv = vec![128u8; w * h / 2];
    for cy in 0..h / 2 {
        for cx in 0..w / 2 {
            let (x, yy) = ((cx * 2) as f32 + dx, (cy * 2) as f32 + dy);
            uv[cy * w + cx * 2] = (112.0 + 32.0 * noise(seed + 3, x, yy, 64.0)) as u8;
            uv[cy * w + cx * 2 + 1] = (112.0 + 32.0 * noise(seed + 4, x, yy, 64.0)) as u8;
        }
    }
    Frame {
        w,
        h,
        y,
        uv,
        pts: Time {
            value: (t * 1000.0).round() as i64,
            scale: 1000,
        },
    }
}

/// The same scene, still: a camera on a tripod.
fn still_scene(w: usize, h: usize, seed: u64, t: f64) -> Frame {
    scene(w, h, seed, 0.0, 0.0, t)
}

/// A panning shot, a new place every 3 s (a cut).
fn moving_scene(w: usize, h: usize, t: f64) -> Frame {
    let shot = (t / 3.0).floor() as u64;
    let within = (t - shot as f64 * 3.0) as f32;
    scene(
        w,
        h,
        1000 + shot * 7,
        90.0 * within + 37.0 * shot as f32,
        25.0 * within,
        t,
    )
}

/// "Letters": 5×7 cells of strokes `cell` px each, `n` of them from `seed`, laid from (x, y).
/// Returns the stroke mask over the frame and the text's box.
fn letters(
    w: usize,
    h: usize,
    x: usize,
    y: usize,
    n: usize,
    cell: usize,
    seed: u64,
) -> (Vec<bool>, Rect) {
    let mut m = vec![false; w * h];
    let (mut x1, mut y1) = (x, y);
    for k in 0..n {
        let lx = x + k * cell * 6;
        // Every letter has a stem and some bars, so it reads as strokes, not noise.
        for r in 0..7 {
            for c in 0..5 {
                let on = c == 0
                    || r == 0
                    || r == 6
                    || hash(seed + (k * 35 + r * 5 + c) as u64).is_multiple_of(3);
                if !on {
                    continue;
                }
                for yy in y + r * cell..y + (r + 1) * cell {
                    for xx in lx + c * cell..lx + (c + 1) * cell {
                        if xx < w && yy < h {
                            m[yy * w + xx] = true;
                            x1 = x1.max(xx + 1);
                            y1 = y1.max(yy + 1);
                        }
                    }
                }
            }
        }
    }
    (m, (x, y, x1, y1))
}

/// Blend colour (Y, Cb, Cr) over `f` where `mask`, with opacity `alpha`.
fn draw(f: &mut Frame, mask: &[bool], colour: (u8, u8, u8), alpha: f32) {
    let w = f.w;
    for (i, &on) in mask.iter().enumerate() {
        if on {
            f.y[i] =
                (f32::from(f.y[i]) * (1.0 - alpha) + f32::from(colour.0) * alpha).round() as u8;
            let (x, y) = (i % w, i / w);
            if x % 2 == 0 && y % 2 == 0 {
                let c = (y / 2) * w + x;
                f.uv[c] = (f32::from(f.uv[c]) * (1.0 - alpha) + f32::from(colour.1) * alpha).round()
                    as u8;
                f.uv[c + 1] = (f32::from(f.uv[c + 1]) * (1.0 - alpha) + f32::from(colour.2) * alpha)
                    .round() as u8;
            }
        }
    }
}

fn iou(a: Rect, b: Rect) -> f64 {
    let ix = a.2.min(b.2).saturating_sub(a.0.max(b.0));
    let iy = a.3.min(b.3).saturating_sub(a.1.max(b.1));
    let i = (ix * iy) as f64;
    let area = |r: Rect| ((r.2 - r.0) * (r.3 - r.1)) as f64;
    i / (area(a) + area(b) - i)
}

fn measure(frames: &[Frame], duration: f64) -> (Plan, Vec<Detection>) {
    let plan = Plan::fit_window(
        None,
        frames,
        duration,
        &Options::default(),
        &Default::default(),
    )
    .unwrap();
    let mut found = vec![];
    detect::record(&mut found, &plan, 0., [0., duration]);
    (plan, found)
}

fn caption(frame: &mut Frame, y: usize) {
    let (m, _) = letters(frame.w, frame.h, 150, y, 10, 3, 21);
    let mut outline = vec![false; m.len()];
    for (i, _) in m.iter().enumerate().filter(|(_, b)| **b) {
        for j in i / frame.w - 2..=i / frame.w + 2 {
            let x = i % frame.w;
            outline[j * frame.w + x - 2..=j * frame.w + x + 2].fill(true);
        }
    }
    draw(frame, &outline, (19, 128, 128), 1.);
    draw(frame, &m, (201, 38, 156), 1.);
}

#[test]
fn a_caption_is_covered_from_its_first_frame_to_its_last() {
    let mut frames = (0..60)
        .map(|k| moving_scene(480, 270, k as f64 / 10.))
        .collect::<Vec<_>>();
    for frame in &mut frames[11..33] {
        caption(frame, 217);
    }
    let samples = frames.iter().step_by(4).cloned().collect::<Vec<_>>();
    let (mut plan, found) = measure(&samples, 6.);
    assert_eq!(
        found.iter().filter(|d| d.kind == Kind::Subs).count(),
        1,
        "{found:?}"
    );
    for (i, f) in frames.iter().enumerate() {
        let mut copy = f.clone();
        plan.apply(&mut copy).unwrap();
        assert_eq!(copy.y != f.y, (11..33).contains(&i), "frame {i}");
    }
}

#[test]
fn subtitles_leave_scene_text_and_a_name_bar_alone() {
    let mut shots = (0..20)
        .map(|k| moving_scene(480, 270, k as f64 / 5.))
        .collect::<Vec<_>>();
    for (i, shot) in shots.iter_mut().enumerate() {
        if i % 8 < 6 {
            caption(shot, 216);
        }
        let (mask, _) = letters(480, 270, 20 + i, if i < 10 { 118 } else { 208 }, 4, 2, 73);
        draw(shot, &mask, (225, 128, 128), 1.);
    }
    let (mut plan, found) = measure(&shots, 4.);
    assert!(found.iter().any(|d| d.kind == Kind::Subs));
    for f in &shots {
        let mut out = f.clone();
        plan.apply(&mut out).unwrap();
        for y in 0..270 {
            assert_eq!(out.y[y * 480..y * 480 + 108], f.y[y * 480..y * 480 + 108]);
        }
    }
}

/// Static, opaque, white HUD text over moving footage: what a bodycam's corner block looks like.
fn stamp_footage(w: usize, h: usize, lines: &[Rect]) -> (Vec<Frame>, Vec<Vec<bool>>) {
    let masks: Vec<Vec<bool>> = lines
        .iter()
        .enumerate()
        .map(|(k, r)| letters(w, h, r.0, r.1, (r.2 - r.0) / 18, 3, 50 + k as u64).0)
        .collect();
    let frames = (0..24)
        .map(|k| {
            let mut f = moving_scene(w, h, k as f64 * 1.3);
            for m in &masks {
                draw(&mut f, m, (235, 128, 128), 1.0);
            }
            f
        })
        .collect();
    (frames, masks)
}

/// #92: the cleaner faded the officer's name line of a bodycam's corner stamp: the time and the
/// unit read as a stamp, the name didn't.
#[test]
fn the_whole_camera_stamp_block_is_kept() {
    let (w, h) = (480, 270);
    let lines = [(10, 8, 172, 29), (10, 32, 136, 53)];
    let (frames, _) = stamp_footage(w, h, &lines);

    let (mut plan, found) = measure(&frames, 32.);
    assert!(found.is_empty(), "{found:?}");
    for f in &frames {
        let mut out = f.clone();
        plan.apply(&mut out).unwrap();
        assert_eq!(out.y, f.y);
    }
}

#[test]
fn a_logo_the_subtitles_pass_over_is_still_a_logo() {
    let shots: Vec<_> = (0..40)
        .map(|k| moving_scene(480, 270, k as f64 * 0.23))
        .collect();
    let (mut frames, mark) = watermarked(480, 270, (50, 215), 0.4, &shots);
    for f in &mut frames[12..19] {
        caption(f, 215);
    }
    let (_, found) = measure(&frames, 9.2);
    assert!(
        found
            .iter()
            .any(|d| d.kind == Kind::Logo && iou(d.bbox, mark) > 0.4),
        "{found:?}"
    );
    assert!(found.iter().any(|d| d.kind == Kind::Subs), "{found:?}");
}
/// A see-through white mark, drawn at `alpha` on every frame.
fn watermarked(
    w: usize,
    h: usize,
    at: (usize, usize),
    alpha: f32,
    frames: &[Frame],
) -> (Vec<Frame>, Rect) {
    let (m, bb) = letters(w, h, at.0, at.1, 8, 3, 7);
    let out = frames
        .iter()
        .map(|f| {
            let mut f = f.clone();
            draw(&mut f, &m, (235, 128, 128), alpha);
            f
        })
        .collect();
    (out, bb)
}

/// #69: BODYCAM GOAT, the large NYDETECTIVE and the faint Midwest Patrol, static and
/// see-through, weren't found: OCR on the median frame didn't read them.
#[test]
fn a_faint_static_watermark_is_found_without_ocr() {
    let (w, h) = (480, 270);
    let shots: Vec<Frame> = (0..40)
        .map(|k| moving_scene(w, h, k as f64 * 0.77))
        .collect();
    for alpha in [0.25, 0.4] {
        let (frames, mark) = watermarked(w, h, (170, 215), alpha, &shots);
        let (_, found) = measure(&frames, 40.);
        assert_eq!(found.len(), 1, "alpha {alpha}: {found:#?}");
        assert_eq!(found[0].kind, Kind::Logo);
        assert!(
            iou(found[0].bbox, mark) > 0.6,
            "alpha {alpha}: found {:?}, mark {mark:?}",
            found[0].bbox
        );
    }
    // Nothing on clean footage, moving or still (a tripod shot holds every edge).
    let (_, found) = measure(&shots, 40.);
    assert!(found.is_empty(), "{found:#?}");
    let tripod: Vec<Frame> = (0..40).map(|k| still_scene(w, h, 5, k as f64)).collect();
    let (_, found) = measure(&tripod, 40.);
    assert!(found.is_empty(), "{found:#?}");
    // A car's hood across the bottom of a moving shot is no watermark.
    let hood: Vec<Frame> = shots
        .iter()
        .map(|f| {
            let mut f = f.clone();
            for y in 220..h {
                for x in 0..w {
                    f.y[y * w + x] = 40 + ((x / 60) % 2) as u8 * 6;
                }
            }
            f
        })
        .collect();
    let (_, found) = measure(&hood, 40.);
    assert!(found.is_empty(), "{found:#?}");
}

// ---- removal ---------------------------------------------------------------------------------

/// Mean absolute luma error of `got` against `want` inside `r`.
fn luma_err(got: &Frame, want: &Frame, r: Rect) -> f64 {
    let mut s = 0.0;
    for y in r.1..r.3 {
        for x in r.0..r.2 {
            let i = y * got.w + x;
            s += (f64::from(got.y[i]) - f64::from(want.y[i])).abs();
        }
    }
    s / ((r.2 - r.0) * (r.3 - r.1)) as f64
}

fn run(opts: &RemoveOptions, samples: &[Frame], frames: &[Frame]) -> (Vec<Frame>, PipelineStats) {
    let size = (frames[0].w, frames[0].h);
    let duration = frames.last().unwrap().pts.seconds() + 0.1;
    let (automatic, found) = if opts.custom_regions.is_empty() {
        measure(samples, duration)
    } else {
        (Plan::empty(size), vec![])
    };
    let (dets, methods) = opts.resolve(&found, size).unwrap();
    let search = Searches::new(opts, &dets, 0., duration);
    let mut plan = if search.options.guides.is_empty() {
        automatic
    } else {
        Plan::fit_window(
            None,
            samples,
            duration,
            &search.options,
            &Default::default(),
        )
        .unwrap()
    };
    let tracked =
        Repair::fit_tracked_marks(size, samples, &dets.iter().collect::<Vec<_>>(), &methods);
    let mut repair = Repair::new(
        0.,
        duration,
        &plan.regions,
        &search,
        &dets,
        &methods,
        &tracked,
        opts.smooth,
    );
    let mut window = plan.window(15., 0.);
    let mut out = vec![];
    for f in frames {
        window.push(f.clone()).unwrap();
        if let Some(p) = window.pop(false) {
            out.push(plan.repair_selected(p, &mut repair).unwrap());
        }
    }
    while let Some(p) = window.pop(true) {
        out.push(plan.repair_selected(p, &mut repair).unwrap());
    }
    (out, repair.stats)
}
fn manual(
    bbox: [f64; 4],
    start: f64,
    end: f64,
    method: Option<Method>,
) -> edit_clean::CustomRegion {
    edit_clean::CustomRegion {
        bbox,
        start: Some(start),
        end: Some(end),
        method,
        id: None,
        subs: false,
        track: false,
    }
}

/// #68: auto filled hand-drawn boxes with math or texture and left a ghost, black splotches and a
/// mirrored word; the summary said which method went where. Now a see-through mark under a hand
/// box is learned from the frames and undone only when that takes it out of them; an opaque one
/// is filled (explicit smooth fill); texture never mirrors in what's beside a hand box.
#[test]
fn auto_on_a_hand_drawn_box_undoes_a_see_through_mark_and_fills_an_opaque_one() {
    let (w, h) = (320, 180);
    let clean: Vec<Frame> = (0..45)
        .map(|k| moving_scene(w, h, k as f64 / 10.0))
        .collect();
    for (alpha, undone) in [(0.45, true), (1.0, false)] {
        let (frames, mark) = watermarked(w, h, (60, 140), alpha, &clean);
        let opts = RemoveOptions {
            custom_regions: vec![manual(
                [
                    (mark.0 - 6) as f64,
                    (mark.1 - 6) as f64,
                    (mark.2 + 6) as f64,
                    (mark.3 + 6) as f64,
                ],
                0.0,
                4.5,
                None,
            )],
            ..RemoveOptions::default()
        };

        let (out, stats) = run(&opts, &frames, &frames);
        let region = stats.regions.get("custom1").copied().unwrap_or_default();
        assert_eq!(stats.texture, 0, "{stats:?}");
        if undone {
            assert!(
                region.math > 0 && region.smooth == 0,
                "alpha {alpha}: {stats:?}"
            );
            let err = out
                .iter()
                .zip(&clean)
                .map(|(o, c)| luma_err(o, c, mark))
                .sum::<f64>()
                / out.len() as f64;
            let before = frames
                .iter()
                .zip(&clean)
                .map(|(f, c)| luma_err(f, c, mark))
                .sum::<f64>()
                / out.len() as f64;
            // Against the same box filled smooth.
            let mut opts = opts.clone();
            opts.custom_regions[0].method = Some(Method::Smooth);

            let smooth = run(&opts, &frames, &frames)
                .0
                .iter()
                .zip(&clean)
                .map(|(o, c)| luma_err(o, c, mark))
                .sum::<f64>()
                / out.len() as f64;
            eprintln!("alpha {alpha}: before {before:.1}, undone {err:.1}, smooth {smooth:.1}");
            assert!(
                err < before * 0.3 && err < smooth * 0.4,
                "alpha {alpha}: {err:.1} left of {before:.1}, smooth {smooth:.1}"
            );
        } else {
            assert!(
                region.math == 0 && region.smooth > 0,
                "alpha {alpha}: {stats:?}"
            );
            let mut strict = opts.clone();
            strict.custom_regions[0].method = Some(Method::Math);
            let (untouched, stats) = run(&strict, &frames, &frames);
            assert_eq!((stats.smooth, stats.texture), (0, 0));
            assert!(untouched
                .iter()
                .zip(&frames)
                .all(|(a, b)| a.y == b.y && a.uv == b.uv));
        }
    }
}

/// A black censor bar burned into the bottom of the source is not an overlay. A hand box that
/// follows it leaves the picture alone; one that only runs across it fills what's beside it.
#[test]
fn a_hand_box_never_paints_over_a_censor_bar() {
    let (w, h) = (384, 216);
    let bar = |f: &Frame| -> Vec<u8> {
        (198..216)
            .flat_map(|y| f.y[y * w + 84..y * w + 250].to_vec())
            .chain((99..108).flat_map(|y| f.uv[y * w + 84..y * w + 250].to_vec()))
            .collect()
    };
    let frames: Vec<Frame> = (0..6)
        .map(|k| {
            let mut f = moving_scene(w, h, k as f64 / 10.0);
            for y in 198..216 {
                f.y[y * w + 84..y * w + 250].fill(16);
            }
            for y in 99..108 {
                f.uv[y * w + 84..y * w + 250].fill(128);
            }
            f
        })
        .collect();
    for (bbox, follows) in [
        ([70., 180., 290., 216.], true),
        ([146., 180., 320., 216.], false),
    ] {
        for method in [Method::Smooth, Method::Texture, Method::Auto] {
            let opts = RemoveOptions {
                custom_regions: vec![manual(bbox, 0., 1., Some(method))],
                ..RemoveOptions::default()
            };
            let (out, stats) = run(&opts, &frames, &frames);
            for (a, b) in out.iter().zip(&frames) {
                assert!(bar(a) == bar(b), "{method:?} {bbox:?}");
                assert_eq!(a.y == b.y, follows, "{method:?} {bbox:?}");
            }
            assert_eq!(stats.kept, if follows { 6 } else { 0 }, "{stats:?}");
        }
    }
    // A black band right across the frame is a matte: nothing sticks out of it to protect.
    let mut matted = frames;
    for f in &mut matted {
        f.y[198 * w..].fill(16);
        f.uv[99 * w..].fill(128);
    }
    let opts = RemoveOptions {
        custom_regions: vec![manual(
            [70., 180., 290., 216.],
            0.,
            1.,
            Some(Method::Smooth),
        )],
        ..RemoveOptions::default()
    };
    let (out, _) = run(&opts, &matted, &matted);
    assert!(out.iter().zip(&matted).all(|(a, b)| a.y != b.y));
}

/// A mark `m` (`mw` wide) moved so its top-left is at (x, y), as a frame-sized mask.
fn shifted(
    m: &[bool],
    mw: usize,
    mh: usize,
    (w, h): (usize, usize),
    x: usize,
    y: usize,
) -> Vec<bool> {
    let mut out = vec![false; w * h];
    for my in 0..mh {
        for mx in 0..mw {
            if m[my * mw + mx] && x + mx < w && y + my < h {
                out[(y + my) * w + x + mx] = true;
            }
        }
    }
    out
}

/// Mean absolute luma error over the pixels of `mask`.
fn err_on(got: &Frame, want: &Frame, mask: &[bool]) -> f64 {
    let (mut s, mut n) = (0.0, 0usize);
    for (i, &on) in mask.iter().enumerate() {
        if on {
            s += (f64::from(got.y[i]) - f64::from(want.y[i])).abs();
            n += 1;
        }
    }
    s / n.max(1) as f64
}

/// #80: a see-through logo wandering over the whole video, boxed by hand second by second:
/// every fill left a patch the size of the logo, and `=math` on a hand box did nothing.
#[test]
fn a_moving_see_through_watermark_is_undone_not_smudged() {
    let (w, h) = (480, 270);
    let fps = 15.0;
    let n = 150;
    // The mark: two lines of letters, ~20% × 17% of the frame, white at 35%.
    let (mw, mh) = (100, 46);
    let mut m = letters(mw, mh, 2, 2, 4, 4, 11).0;
    let second = letters(mw, mh, 14, 32, 3, 2, 12).0;
    for (a, b) in m.iter_mut().zip(second) {
        *a |= b;
    }
    let at = |k: usize| {
        let t = k as f64 / fps;
        let x = 60.0 + 280.0 * (0.5 + 0.5 * (t * 0.5).sin());
        let y = 40.0 + 150.0 * (0.5 + 0.5 * (t * 0.37 + 1.0).cos());
        (x as usize, y as usize)
    };
    let clean: Vec<Frame> = (0..n).map(|k| moving_scene(w, h, k as f64 / fps)).collect();
    let marks: Vec<Vec<bool>> = (0..n)
        .map(|k| shifted(&m, mw, mh, (w, h), at(k).0, at(k).1))
        .collect();
    let frames: Vec<Frame> = clean
        .iter()
        .zip(&marks)
        .map(|(f, mk)| {
            let mut f = f.clone();
            draw(&mut f, mk, (235, 128, 128), 0.35);
            f
        })
        .collect();
    // Hand boxes, one a second, around where it went that second, a little loose and off.
    let boxes = |method: Method| -> Vec<edit_clean::CustomRegion> {
        (0..10)
            .map(|sec| {
                let ks = sec * 15..(sec + 1) * 15;
                let x0 = ks.clone().map(|k| at(k).0).min().unwrap();
                let y0 = ks.clone().map(|k| at(k).1).min().unwrap();
                let x1 = ks.clone().map(|k| at(k).0 + mw).max().unwrap();
                let y1 = ks.map(|k| at(k).1 + mh).max().unwrap();
                let j = |v: usize, s: u64| {
                    (v as f64 + (hash(sec as u64 * 7 + s) % 13) as f64 - 6.0).clamp(0.0, 479.0)
                };
                manual(
                    [
                        j(x0.saturating_sub(4), 1),
                        j(y0.saturating_sub(4), 2),
                        j(x1 + 4, 3),
                        j(y1 + 4, 4).min(269.0),
                    ],
                    sec as f64,
                    sec as f64 + 1.0,
                    Some(method),
                )
            })
            .collect()
    };
    let samples: Vec<Frame> = frames.iter().step_by(3).cloned().collect();
    let mut errs = vec![];
    for method in [Method::Smooth, Method::Math] {
        let opts = RemoveOptions {
            custom_regions: boxes(method),
            ..RemoveOptions::default()
        };

        let (out, stats) = run(&opts, &samples, &frames);
        assert_eq!(out.len(), n);
        // Over the mark's own pixels, and over the patch around it a fill would touch.
        let on_mark = out
            .iter()
            .zip(&clean)
            .zip(&marks)
            .map(|((o, c), mk)| err_on(o, c, mk))
            .sum::<f64>()
            / n as f64;
        let around = out
            .iter()
            .zip(&clean)
            .enumerate()
            .map(|(k, (o, c))| {
                let (x, y) = at(k);
                luma_err(o, c, (x, y, (x + mw).min(w), (y + mh).min(h)))
            })
            .sum::<f64>()
            / n as f64;
        errs.push((method, on_mark, around, stats));
    }
    let before = frames
        .iter()
        .zip(&clean)
        .zip(&marks)
        .map(|((f, c), mk)| err_on(f, c, mk))
        .sum::<f64>()
        / n as f64;
    let (smooth, math) = (&errs[0], &errs[1]);
    eprintln!("on the mark: before {before:.1}, smooth {:.1}, math {:.1}; its box: smooth {:.1}, math {:.1}", smooth.1, math.1, smooth.2, math.2);
    assert!(
        math.3.math > 0 && math.3.smooth == 0,
        "math undid it: {:?}",
        math.3
    );
    assert!(
        math.1 < before * 0.25,
        "math left the mark: {:.1} of {before:.1}",
        math.1
    );
    assert!(
        math.2 < smooth.2 * 0.4,
        "math's patch {:.1} against smooth's {:.1}",
        math.2,
        smooth.2
    );
}

/// Mean absolute chroma error (Cb + Cr) of `got` against `want` over the chroma pairs of `r`.
fn chroma_err(got: &Frame, want: &Frame, r: Rect) -> f64 {
    let (mut s, mut n) = (0.0, 0usize);
    for cy in r.1 / 2..r.3 / 2 {
        for cx in r.0 / 2..r.2 / 2 {
            let c = cy * got.w + cx * 2;
            s += (f64::from(got.uv[c]) - f64::from(want.uv[c])).abs()
                + (f64::from(got.uv[c + 1]) - f64::from(want.uv[c + 1])).abs();
            n += 1;
        }
    }
    s / n.max(1) as f64
}

/// #92: magenta, pink and purple captions left a coloured smear where they were. A caption with
/// a soft glow, its box found short of its letters (as the luma-only scan found coloured ones,
/// measured again on the colour planes): the fill leaves no more colour than for white.
#[test]
fn a_coloured_caption_leaves_no_tint() {
    let (w, h) = (960, 540);
    let n = 30;
    let clean: Vec<Frame> = (0..n)
        .map(|k| moving_scene(w, h, k as f64 / 15.0))
        .collect();
    let (core, bb) = letters(w, h, 250, 420, 14, 4, 21);
    // A glow fading from half to nothing over 8 px round the letters.
    let mut glow = vec![0f32; w * h];
    for (i, &on) in core.iter().enumerate() {
        if on {
            let (x, y) = (i % w, i / w);
            for yy in y.saturating_sub(8)..(y + 9).min(h) {
                for xx in x.saturating_sub(8)..(x + 9).min(w) {
                    let d =
                        ((xx as f32 - x as f32).powi(2) + (yy as f32 - y as f32).powi(2)).sqrt();
                    let a = (0.5 * (1.0 - d / 9.0)).max(0.0);
                    let j = yy * w + xx;
                    glow[j] = glow[j].max(a);
                }
            }
        }
    }
    let caption = (bb.0 - 10, bb.1 - 10, bb.2 + 10, bb.3 + 10);

    const SHORT: usize = 8;
    let mut pointed = manual(
        [
            (bb.0 + SHORT) as f64,
            (bb.1 + 2) as f64,
            (bb.2 - SHORT) as f64,
            (bb.3 - 2) as f64,
        ],
        0.,
        2.,
        None,
    );
    pointed.subs = true;
    let opts = RemoveOptions {
        custom_regions: vec![pointed],
        ..RemoveOptions::default()
    };
    let mut results = vec![];
    for (name, colour) in [
        ("white", (235u8, 128u8, 128u8)),
        ("magenta", (106, 200, 220)),
        ("purple", (70, 190, 170)),
    ] {
        let frames: Vec<Frame> = clean
            .iter()
            .map(|f| {
                let mut f = f.clone();
                for (i, &a) in glow.iter().enumerate() {
                    if a > 0.0 {
                        let (x, y) = (i % w, i / w);
                        f.y[i] = (f32::from(f.y[i]) * (1.0 - a) + f32::from(colour.0) * a) as u8;
                        if x % 2 == 0 && y % 2 == 0 {
                            let c = (y / 2) * w + x;
                            f.uv[c] =
                                (f32::from(f.uv[c]) * (1.0 - a) + f32::from(colour.1) * a) as u8;
                            f.uv[c + 1] = (f32::from(f.uv[c + 1]) * (1.0 - a)
                                + f32::from(colour.2) * a)
                                as u8;
                        }
                    }
                }
                draw(&mut f, &core, colour, 1.0);
                f
            })
            .collect();

        let (out, stats) = run(&opts, &frames, &frames);
        assert!(
            stats.math > 0,
            "{name}: no lettering matched a targeted box"
        );
        let tint = out
            .iter()
            .zip(&clean)
            .map(|(o, c)| chroma_err(o, c, caption))
            .sum::<f64>()
            / n as f64;
        let before = frames
            .iter()
            .zip(&clean)
            .map(|(o, c)| chroma_err(o, c, caption))
            .sum::<f64>()
            / n as f64;
        let luma = out
            .iter()
            .zip(&clean)
            .map(|(o, c)| luma_err(o, c, caption))
            .sum::<f64>()
            / n as f64;
        eprintln!("{name}: chroma before {before:.1} after {tint:.1}; luma after {luma:.1}");
        results.push((tint, luma));
    }
    // A coloured caption leaves no more colour than a white one does.
    for r in &results[1..] {
        assert!(r.0 <= results[0].0 * 1.3 + 0.5, "{results:?}");
    }
}

/// Moving overlay identification uses no transcript or hand-supplied boxes.
/// The matching scene without the mark and an opaque moving sign must be left alone.
#[test]
fn a_drifting_repeated_mark_is_split_out_as_a_moving_logo() {
    let (w, h) = (480, 270);
    let (mw, mh) = (100, 46);
    let mut ink = letters(mw, mh, 2, 2, 4, 4, 11).0;
    for (dst, src) in ink.iter_mut().zip(letters(mw, mh, 14, 32, 3, 2, 12).0) {
        *dst |= src;
    }
    let mut clean = vec![];
    let mut masks = vec![];
    for k in 0..54 {
        let time = k as f64 / 6.;
        let left = (165. + 115. * (time * 0.7).sin()) as usize;
        let top = (108. + 37. * (time * 0.47).cos()) as usize;
        clean.push(moving_scene(w, h, time));
        masks.push(shifted(&ink, mw, mh, (w, h), left, top));
    }
    let add = |alpha| {
        let mut result = clean.clone();
        for (f, mask) in result.iter_mut().zip(&masks) {
            draw(f, mask, (235, 128, 128), alpha);
        }
        result
    };
    let marked = add(0.35);
    let (_, found) = measure(&marked, 9.);
    let moving = found
        .iter()
        .filter(|d| d.kind == Kind::MovingLogo)
        .collect::<Vec<_>>();
    assert_eq!(moving.len(), 1, "{found:?}");
    assert!(moving[0].spans.len() > 20);
    assert!(moving[0].bbox.2 - moving[0].bbox.0 > w / 2);

    let (out, stats) = run(&RemoveOptions::default(), &marked, &marked);
    let error = |frames: &[Frame]| {
        frames
            .iter()
            .zip(&clean)
            .zip(&masks)
            .map(|((f, c), m)| err_on(f, c, m))
            .sum::<f64>()
            / frames.len() as f64
    };
    let (before, after) = (error(&marked), error(&out));
    assert!(
        after < before * 0.6,
        "moved ink residual {after:.1}, before {before:.1}"
    );
    assert!(stats.math > 40 && stats.smooth == 0);
    for scene in [&clean, &add(1.)] {
        let (_, other) = measure(scene, 9.);
        assert!(!other.iter().any(|d| d.kind == Kind::MovingLogo));
    }
}
