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
    detect_text_with_options, detect_with_ignored_color, drop_changing_statics, Detection, Frame,
    FramePipeline, Kind, Method, RemoveOptions, SmoothOptions, Span, TextBox, Time,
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

fn tb(r: Rect, text: &str) -> TextBox {
    TextBox {
        text: text.into(),
        confidence: 1.0,
        x0: r.0,
        y0: r.1,
        x1: r.2,
        y1: r.3,
    }
}

// ---- detection -------------------------------------------------------------------------------

/// #92: a caption flashed through for a frame or two at each change, because a span reached only
/// half a scan past where it was last seen.
#[test]
fn a_caption_is_covered_from_its_first_frame_to_its_last() {
    let frame = (960, 540);
    let caption = (300, 460, 660, 500);
    for (step, on, off) in [
        (0.5, 1.1, 3.3),
        (0.5, 1.49, 3.01),
        (1.0, 10.05, 14.95),
        (1.0, 10.95, 13.02),
    ] {
        let scans: Vec<(f64, Vec<TextBox>)> = (0..40)
            .map(|k| {
                let t = k as f64 * step;
                let boxes = if t >= on && t < off {
                    vec![tb(caption, "")]
                } else {
                    vec![]
                };
                (t, boxes)
            })
            .collect();
        let found = detect_text_with_options(&scans, step, 40.0 * step, frame, &[], &[]);
        assert_eq!(found.len(), 1, "step {step}: {found:?}");
        let s = found[0].spans[0];
        assert!(
            s.start <= on && s.end >= off,
            "step {step}: text on {on}–{off}s, span {}–{}",
            s.start,
            s.end
        );
        // …and no more than a step either side of what was seen.
        assert!(on - s.start <= step + 1e-9 && s.end - off <= step + 1e-9);
    }
}

/// #69: one `text1` held subtitles, a logo, a hoodie, name bars and a nameplate, so the scene's
/// text couldn't be kept without dropping the subtitles.
#[test]
fn subtitles_scene_text_and_name_bars_are_found_apart() {
    let frame = (960, 540);
    let mut scans = vec![];
    for k in 0..120 {
        let t = k as f64 * 0.5;
        let mut boxes = vec![];
        // Subtitles: centred, 4 s lines of changing width, with gaps.
        let line = k / 8;
        if k % 8 < 6 {
            let half = 120 + (hash(line as u64) % 180) as usize;
            boxes.push(tb((480 - half, 440, 480 + half, 480), ""));
        }
        // A hoodie's print, mid-left, overlapping where wide subtitles' rows don't reach.
        if (20..40).contains(&k) {
            boxes.push(tb((200, 300, 330, 340), ""));
        }
        // A name bar, bottom left, overlapping the subtitles' row and their widest lines.
        if (50..70).contains(&k) {
            boxes.push(tb((40, 430, 290, 470), ""));
        }
        // A sign that sits across where the hoodie was and the name bar's top: no chain.
        if (80..90).contains(&k) {
            boxes.push(tb((250, 330, 420, 360), ""));
        }
        scans.push((t, boxes));
    }
    let found = detect_text_with_options(&scans, 0.5, 60.0, frame, &[], &[]);
    let subs: Vec<&Detection> = found.iter().filter(|d| d.kind == Kind::Subs).collect();
    assert_eq!(subs.len(), 1, "{found:#?}");
    // The subtitles alone: every span centred.
    for s in &subs[0].spans {
        assert!(
            ((s.bbox.0 + s.bbox.2) / 2).abs_diff(480) < 20,
            "{:?} in subs",
            s.bbox
        );
    }
    // Hoodie, name bar and sign: each its own `text`.
    let texts: Vec<&Detection> = found.iter().filter(|d| d.kind == Kind::Text).collect();
    assert_eq!(texts.len(), 3, "{found:#?}");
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
    let ocr = vec![
        tb(lines[0], "2026-12-05 14:22:08 -0500"),
        tb(lines[1], "OFC J SMITH"),
    ];
    let (found, ignored) = detect_with_ignored_color(&frames, |_| Ok(ocr.clone())).unwrap();
    assert!(
        found
            .iter()
            .all(|d| iou(d.bbox, lines[1]) < 0.1 && iou(d.bbox, lines[0]) < 0.1),
        "a stamp line was taken for a logo: {found:#?}"
    );
    assert_eq!(ignored.len(), 2, "both lines are the stamp: {ignored:?}");
    // In timed scans too: the name line beside the clock never becomes text to remove.
    let scans: Vec<(f64, Vec<TextBox>)> = (0..30)
        .map(|k| {
            (
                k as f64 * 0.5,
                if k % 10 < 5 { ocr.clone() } else { vec![] },
            )
        })
        .collect();
    assert!(detect_text_with_options(&scans, 0.5, 15.0, (w, h), &[], &[]).is_empty());
}

/// #69: a logo with subtitles passing over it was dropped as subtitles, and never removed.
#[test]
fn a_logo_the_subtitles_pass_over_is_still_a_logo() {
    let frame = (960, 540);
    let logo = (380, 470, 580, 500);
    let d = Detection {
        kind: Kind::Logo,
        id: "logo1".into(),
        hash: "0".into(),
        text: "BODYCAM GOAT".into(),
        bbox: logo,
        frame,
        pixels: vec![1],
        spans: vec![],
        manual: false,
    };
    let scans: Vec<(f64, Vec<TextBox>)> = (0..60)
        .map(|k| {
            let mut boxes = vec![tb(logo, "BODYCAM GOAT")];
            // Subtitles on the logo's own rows, mostly inside its box, some wider than it.
            if k % 6 < 4 {
                let half = 100 + (hash(k / 6) % 60) as usize;
                boxes.push(tb((480 - half, 466, 480 + half, 498), ""));
            }
            (k as f64 * 0.5, boxes)
        })
        .collect();
    let mut statics = vec![d];
    assert!(drop_changing_statics(&mut statics, &scans, frame).is_empty());
    assert_eq!(statics.len(), 1);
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
        let (found, _) = detect_with_ignored_color(&frames, |_| Ok(vec![])).unwrap();
        assert_eq!(found.len(), 1, "alpha {alpha}: {found:#?}");
        assert_eq!(found[0].kind, Kind::Logo);
        assert!(
            iou(found[0].bbox, mark) > 0.6,
            "alpha {alpha}: found {:?}, mark {mark:?}",
            found[0].bbox
        );
    }
    // Nothing on clean footage, moving or still (a tripod shot holds every edge).
    let (found, _) = detect_with_ignored_color(&shots, |_| Ok(vec![])).unwrap();
    assert!(found.is_empty(), "{found:#?}");
    let tripod: Vec<Frame> = (0..40).map(|k| still_scene(w, h, 5, k as f64)).collect();
    let (found, _) = detect_with_ignored_color(&tripod, |_| Ok(vec![])).unwrap();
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
    let (found, _) = detect_with_ignored_color(&hood, |_| Ok(vec![])).unwrap();
    assert!(found.is_empty(), "{found:#?}");
}

// ---- removal ---------------------------------------------------------------------------------

/// Mean absolute luma error of `got` against `want` inside `r`.
#[allow(dead_code)]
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

fn run(pipeline: &mut FramePipeline, frames: &[Frame]) -> Vec<Frame> {
    let mut out = vec![];
    for f in frames {
        out.extend(pipeline.push(f.clone()));
    }
    out.extend(pipeline.flush());
    out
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
    }
}

/// #68: auto filled hand-drawn boxes with math or texture and left a ghost, black splotches and a
/// mirrored word; the summary said which method went where.
#[test]
fn auto_never_mirrors_or_unblends_a_hand_drawn_box_and_says_what_it_did() {
    let (w, h) = (320, 180);
    let clean: Vec<Frame> = (0..30)
        .map(|k| moving_scene(w, h, k as f64 / 10.0))
        .collect();
    let (frames, mark) = watermarked(w, h, (60, 140), 0.45, &clean);
    let opts = RemoveOptions {
        custom_regions: vec![manual(
            [
                (mark.0 - 4) as f64,
                (mark.1 - 4) as f64,
                (mark.2 + 4) as f64,
                (mark.3 + 4) as f64,
            ],
            0.0,
            3.0,
            None,
        )],
        ..RemoveOptions::default()
    };
    let (dets, plan) = opts.resolve(&[], (w, h)).unwrap();
    let refs: Vec<&Detection> = dets.iter().collect();
    let mut p =
        FramePipeline::new((w, h), &frames, &refs, plan, SmoothOptions::default(), None).unwrap();
    let _ = run(&mut p, &frames);
    let stats = p.stats();
    assert_eq!((stats.math, stats.texture), (0, 0), "{stats:?}");
    assert!(
        stats.regions.get("custom1").is_some_and(|r| r.smooth > 0),
        "{stats:?}"
    );
}

#[allow(dead_code)]
fn span(start: f64, end: f64, bbox: Rect) -> Span {
    Span { start, end, bbox }
}
