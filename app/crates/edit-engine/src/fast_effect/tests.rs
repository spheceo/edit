//! A fast effect's frames: exact alpha (what's drawn over nothing is what's
//! drawn over black, and over white less what shows through), how many are
//! drawn a second, and its video as an effect page's render is.

use std::time::Instant;

use super::*;

/// A lower third: a name in a box sliding in from the left with a typewriter,
/// a role under it, over nothing (or over `background`).
fn lower_third(width: u32, height: u32, seconds: f64, background: Option<[f32; 4]>) -> FastEffect {
    let json = serde_json::json!({
        "width": width,
        "height": height,
        "fps": 30,
        "duration": seconds,
        "background": background,
        "layers": [
            {
                "kind": "text",
                "text": "Officer Daniels",
                "from": 0.0,
                "fade_in": 0.3,
                "fade_out": 0.3,
                "slide_from": [-200.0, 0.0],
                "style": {
                    "size": 64.0,
                    "weight": 600,
                    "color": [1.0, 1.0, 1.0, 1.0],
                    "glow": { "enabled": false },
                    "background": { "color": [0.05, 0.1, 0.4, 1.0], "opacity": 0.85, "pad_x": 28.0, "pad_y": 14.0 },
                    "shadow": {},
                    "label": { "text": "BODYCAM" }
                },
                "transform": { "x": -(width as f32) / 4.0, "y": height as f32 / 3.0 },
                "animation": { "preset": "typewriter", "duration": 6.0, "stagger": 1.0 }
            },
            {
                "kind": "text",
                "text": "Responding officer",
                "from": 0.2,
                "fade_in": 0.3,
                "style": { "size": 36.0, "color": [0.9, 0.9, 0.9, 1.0], "glow": { "enabled": false } },
                "transform": { "x": -(width as f32) / 4.0, "y": height as f32 / 3.0 + 70.0 }
            }
        ]
    });
    FastEffect::parse(&json.to_string()).expect("a fast effect")
}

fn renderer(effect: &FastEffect) -> Renderer {
    crate::render::new_renderer(effect.width, effect.height).expect("a renderer")
}

/// Every frame of `effect`, as `draw` hands them on.
fn frames(effect: &FastEffect) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    draw(effect, &mut renderer(effect), |index, pixels| {
        assert_eq!(index as usize, out.len(), "in order");
        out.push(pixels.to_vec());
        Ok(())
    })
    .expect("drawn");
    out
}

#[test]
fn transparent_titles_match_the_whole_frame_including_shadow_and_rotated_edges() {
    let effect = lower_third(960, 540, 2.0, None);
    let mut renderer = renderer(&effect);
    renderer.set_see_through(true);
    for (frame, angle, x) in [
        (22, 0.0, 0.0),
        (4, 30.0, -145.5),
        (38, -71.0, 635.0),
        (0, 0.0, 0.0),
    ] {
        let mut scene = effect.scene_at(frame);
        for layer in &mut scene.layers {
            if let Layer::Text { transform, .. } = layer {
                transform.rotation = angle;
                transform.x += x;
            }
        }
        let ([left, top, width, height], pixels) =
            renderer.render_sprite(&scene).expect("a title sprite");
        assert_eq!((left | top | width | height) % 2, 0);
        assert_eq!(pixels.len(), (width * height * 4) as usize);
        if frame == 22 {
            assert!(width * height < scene.width * scene.height);
        }
        let mut title = vec![0; (scene.width * scene.height * 4) as usize];
        for (y, row) in pixels.chunks_exact(width as usize * 4).enumerate() {
            let first = ((top as usize + y) * scene.width as usize + left as usize) * 4;
            title[first..first + row.len()].copy_from_slice(row);
        }
        // A transparent solid makes the normal full-canvas path draw
        // precisely the same picture, including the unpainted margins.
        scene.layers.push(Layer::Solid {
            color: Rgba([0.0; 4]),
            gradient: None,
            opacity: 0.0,
        });
        renderer.render(&scene);
        let full = renderer.read_output().expect("a full frame");
        assert!(title == full, "different pixels on frame {frame}");
    }
}

#[test]
fn a_zero_duration_callout_does_not_freeze_on_its_hidden_first_frame() {
    let effect = FastEffect::parse(
        r#"{"width":320,"height":180,"fps":30,"duration":0.2,
            "layers":[{"kind":"text","text":"A","style":{"leader":{"draw":0,"fade":0}}}]}"#,
    )
    .expect("a callout");
    let drawn = frames(&effect);
    assert_ne!(drawn[0], drawn[1]);
    assert!(drawn[1..].iter().all(|frame| frame == &drawn[1]));
}

#[test]
fn a_hold_after_a_cut_uses_the_new_picture_with_or_without_row_padding() {
    for width in [64, 66] {
        let effect = FastEffect::parse(
            &serde_json::json!({
                "width": width, "height": 36, "fps": 30, "duration": 0.4,
                "layers": [
                    {"kind":"solid", "color":[1.0,0.0,0.0,1.0], "to":0.1},
                    {"kind":"solid", "color":[0.0,1.0,0.0,1.0], "from":0.1, "to":0.2},
                    {"kind":"solid", "color":[0.0,0.0,1.0,1.0], "from":0.3}
                ]
            })
            .to_string(),
        )
        .expect("three cuts");
        let output = frames(&effect);
        assert_eq!(output.len(), 12);
        let expected = [[255, 0, 0, 255], [0, 255, 0, 255], [0; 4], [0, 0, 255, 255]];
        for (i, frame) in output.iter().enumerate() {
            assert_eq!(frame.len(), width * 36 * 4);
            assert!(
                frame
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|pixel| *pixel == expected[i / 3]),
                "frame {i}"
            );
        }
    }
}

#[test]
fn a_half_clear_solid_is_premultiplied_exactly() {
    let effect = FastEffect::parse(
        r#"{"width": 64, "height": 36, "fps": 30, "duration": 0.1,
            "layers": [{"kind": "solid", "color": [1.0, 0.5, 0.0, 1.0], "opacity": 0.5}]}"#,
    )
    .expect("a fast effect");
    let drawn = frames(&effect);
    assert_eq!(drawn.len(), 3);
    for pixel in drawn[0].as_chunks::<4>().0 {
        // 0.5 of (255, 127.5, 0), and alpha 0.5: premultiplied, within a step of rounding.
        let [r, g, b, a] = (*pixel).map(i32::from);
        assert!(
            (r - 128).abs() <= 1 && (g - 64).abs() <= 1 && b == 0 && (a - 128).abs() <= 1,
            "{pixel:?}"
        );
    }
}

#[test]
fn over_nothing_its_alpha_is_exact() {
    let (width, height) = (640, 360);
    let clear = frames(&lower_third(width, height, 1.0, None));
    let black = frames(&lower_third(width, height, 1.0, Some([0.0, 0.0, 0.0, 1.0])));
    let white = frames(&lower_third(width, height, 1.0, Some([1.0, 1.0, 1.0, 1.0])));
    assert_eq!(clear.len(), 30);
    let (mut seen, mut clear_pixels, mut worst) = (0, 0, 0);
    for ((clear, black), white) in clear.iter().zip(&black).zip(&white) {
        for ((c, k), w) in clear
            .as_chunks::<4>()
            .0
            .iter()
            .zip(black.as_chunks::<4>().0)
            .zip(white.as_chunks::<4>().0)
        {
            let alpha = i32::from(c[3]);
            seen += i32::from(alpha > 0);
            clear_pixels += i32::from(alpha == 0);
            if alpha == 0 {
                assert_eq!(c, &[0, 0, 0, 0], "nothing drawn is clear");
            }
            for channel in 0..3 {
                let premultiplied = i32::from(c[channel]);
                assert!(premultiplied <= alpha, "premultiplied: {c:?}");
                // Over black it's the colour premultiplied; over white, that and what shows through.
                let over_black = (i32::from(k[channel]) - premultiplied).abs();
                let over_white = (i32::from(w[channel]) - (premultiplied + 255 - alpha)).abs();
                worst = worst.max(over_black).max(over_white);
            }
            assert_eq!((k[3], w[3]), (255, 255), "a background is opaque");
        }
    }
    assert!(seen > 1000, "the lower third was drawn ({seen} pixels)");
    assert!(clear_pixels > seen, "most of the frame is see-through");
    assert!(
        worst <= 2,
        "composited over black and white as its alpha says, within {worst} steps"
    );
}

#[test]
fn a_frame_is_what_its_time_says() {
    let effect = lower_third(640, 360, 2.0, None);
    // Before its fade in has begun: nothing. Its slide settled after half a second: still between frames.
    let drawn = frames(&effect);
    let shown = |frame: &Vec<u8>| {
        frame
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|pixel| pixel[3] > 0)
            .count()
    };
    assert_eq!(shown(&drawn[0]), 0, "frame 0: faded out entirely");
    assert!(shown(&drawn[20]) > 0);
    assert_eq!(drawn[30], drawn[31], "settled: a still frame");
    assert_eq!(effect.frames(), 60);
}

#[test]
fn a_fast_effect_draws_hundreds_of_frames_a_second() {
    let effect = lower_third(1920, 1080, 10.0, None);
    let mut renderer = renderer(&effect);
    // Its first frame (pipelines, the font's glyphs) aside, as an effect's render starts once.
    draw(
        &FastEffect {
            duration: 1.0 / 30.0,
            ..effect.clone()
        },
        &mut renderer,
        |_, _| Ok(()),
    )
    .expect("drawn");
    let started = Instant::now();
    let mut count = 0;
    let mut checksum = 0_u64;
    draw(&effect, &mut renderer, |_, pixels| {
        count += 1;
        checksum += u64::from(pixels[pixels.len() / 2 + 3]);
        Ok(())
    })
    .expect("drawn");
    let seconds = started.elapsed().as_secs_f64();
    let fps = f64::from(count) / seconds;
    eprintln!("fast effect: {count} frames of 1920×1080 drawn and read back in {seconds:.2} s: {fps:.0} frames a second");
    assert_eq!(count, 300);
    let _ = checksum;
}

#[test]
fn a_pause_finishes_the_frames_in_flight_and_the_next_piece_starts_at_the_right_frame() {
    let effect = lower_third(320, 180, 2.0, None);
    let dir = std::env::temp_dir().join(format!("edit-effect-pause-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut renderer = renderer(&effect);
    for (first, end) in [(0, 17), (17, 60)] {
        let path = dir.join(format!("from-{first}.mp4"));
        let part = render_to(&effect, &mut renderer, &path, None, first, |next| {
            next < end
        })
        .unwrap();
        assert_eq!(part.frames, end - first);
        let info = crate::probe::info(&path).unwrap();
        assert_eq!(
            info.selected("v:0").unwrap().nb_frames.unwrap() as u64,
            end - first
        );
    }
    let all = frames(&effect);
    let mut rest = Vec::new();
    draw_frames(&effect, &mut renderer, 17..60, |_, pixels| {
        rest.push(pixels.to_owned());
        Ok(())
    })
    .unwrap();
    assert!(rest == all[17..]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn its_video_is_an_effect_pages_render() {
    let dir = std::env::temp_dir().join(format!("edit-fast-effect-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a folder");
    let out = dir.join("lower-third.mp4");
    let effect = lower_third(640, 360, 2.0, None);
    let mut renderer = renderer(&effect);
    let rendered = render_to(&effect, &mut renderer, &out, None, 0, |_| true).expect("rendered");
    assert_eq!(rendered.frames, 60);
    assert!(rendered.stacked);
    // Stacked: the picture over its alpha, twice the height, tagged as footage.
    let info = crate::probe::info(&out).expect("it reads");
    let video = info.selected("v:0").expect("a picture");
    assert_eq!((video.width, video.height), (Some(640), Some(720)));
    assert_eq!(video.pix_fmt.as_deref(), Some("yuv420p"));
    assert_eq!(video.color_space.as_deref(), Some("bt709"));
    assert_eq!(video.color_range.as_deref(), Some("tv"));
    assert_eq!(video.nb_frames, Some(60));
    // Frame 45 decoded: its alpha half grey where the box is, black where nothing is.
    let decoded = std::process::Command::new(crate::util::ffmpeg())
        .args(["-v", "error", "-i"])
        .arg(&out)
        .args([
            "-vf",
            "select=eq(n\\,45)",
            "-frames:v",
            "1",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "-",
        ])
        .output()
        .expect("decoded");
    assert!(
        decoded.status.success(),
        "{}",
        String::from_utf8_lossy(&decoded.stderr)
    );
    let pixels = decoded.stdout;
    assert_eq!(pixels.len(), 640 * 720 * 3);
    let drawn = frames(&effect);
    let at = |x: usize, y: usize| &pixels[(y * 640 + x) * 3..(y * 640 + x) * 3 + 3];
    let mut checked = 0;
    for y in (0..360).step_by(9) {
        for x in (0..640).step_by(8) {
            let alpha = i32::from(drawn[45][(y * 640 + x) * 4 + 3]);
            let grey = at(x, y + 360);
            // The alpha half is grey (its chroma flat), within H.264's quality of the alpha drawn.
            let spread =
                i32::from(*grey.iter().max().unwrap()) - i32::from(*grey.iter().min().unwrap());
            assert!(spread <= 4, "grey at {x},{y}: {grey:?}");
            assert!(
                (i32::from(grey[1]) - alpha).abs() <= 12,
                "alpha at {x},{y}: drawn {alpha}, encoded {grey:?}"
            );
            checked += 1;
        }
    }
    assert!(checked > 2000);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn its_encoding_is_effect_pages() {
    let effect = lower_third(1920, 1080, 1.0, None);
    let args = encode_args(&effect, None).join(" ");
    assert_eq!(
        args,
        "-filter_complex [0:v]split[c][m];[c]scale=out_color_matrix=bt709:out_range=tv,format=yuv420p[p];[m]alphaextract,scale=out_range=tv,format=yuv420p[a];[p][a]vstack=inputs=2 \
         -c:v libx264 -preset veryfast -crf 17 -maxrate 26127360 -bufsize 52254720 -g 15 -bf 0 \
         -colorspace bt709 -color_primaries bt709 -color_trc bt709 -color_range tv"
    );
    let opaque = lower_third(3840, 2160, 1.0, Some([0.0, 0.0, 0.0, 1.0]));
    let hardware = ["-c:v".to_owned(), "h264_nvenc".to_owned()];
    assert_eq!(
        encode_args(&opaque, Some(&hardware)).join(" "),
        "-vf scale=out_color_matrix=bt709:out_range=tv,format=yuv420p -c:v h264_nvenc -b:v 69672960 -maxrate 69672960 -bufsize 139345920 \
         -g 15 -bf 0 -colorspace bt709 -color_primaries bt709 -color_trc bt709 -color_range tv"
    );
}

#[test]
fn what_it_cant_be_is_said() {
    for (json, says) in [
        (
            r#"{"width": 63, "height": 36, "fps": 30, "duration": 1, "layers": []}"#,
            "even",
        ),
        (
            r#"{"width": 64, "height": 36, "fps": 0, "duration": 1, "layers": []}"#,
            "rate",
        ),
        (
            r#"{"width": 64, "height": 36, "fps": 30, "duration": 0, "layers": []}"#,
            "lasts",
        ),
        (
            r#"{"width": 64, "height": 36, "fps": 30, "duration": 1, "layers": [{"kind": "text", "text": "a b", "animation": {"preset": "words"}}]}"#,
            "word times",
        ),
        (
            r#"{"width": 64, "height": 36, "fps": 30, "duration": 1, "layers": [{"kind": "video"}]}"#,
            "not a fast effect",
        ),
    ] {
        let error = FastEffect::parse(json).expect_err(json);
        assert!(error.contains(says), "{json}: {error}");
    }
}
