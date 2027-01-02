//! Compare CPU frames with the same scenes drawn by the preview renderer.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use super::*;
use edit_core::{Blur, BlurShape, BlurStyle, Crop, TextAnimation, TextStyle};

#[test]
fn packed_rgb_rows_match_individual_chroma_cells_through_the_first_translucent_pixel() {
    fn compare<const BGRA: bool>(width: usize, translucent: Option<usize>) {
        let mut seed = 139_171u32;
        let mut source = vec![255; width * 8];
        for (i, pixel) in source.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            pixel[..3].copy_from_slice(&seed.to_le_bytes()[1..]);
            if Some(i) == translucent {
                pixel[3] = 127;
            }
        }
        let (top, bottom) = source.split_at(width * 4);
        let render = |step: usize| {
            let mut planes = [
                vec![48; width],
                vec![75; width],
                vec![128; width / 2],
                vec![87; width / 2],
            ];
            let [y0, y1, u, v] = &mut planes;
            for x in (0..width).step_by(step) {
                let end = x + step;
                video::blend_rgb_rows::<BGRA>(
                    [&top[x * 4..end * 4], &bottom[x * 4..end * 4]],
                    [&mut y0[x..end], &mut y1[x..end]],
                    &mut u[x / 2..end / 2],
                    &mut v[x / 2..end / 2],
                    256,
                );
            }
            planes
        };
        // Two pixels cannot use the eight-pixel fast path.
        assert_eq!(
            render(width),
            render(2),
            "BGRA={BGRA}, alpha at {translucent:?}"
        );
    }
    for width in [2, 8, 10, 30, 1280, 1920] {
        for alpha in [None, Some(0), Some(width + width / 2), Some(2 * width - 1)] {
            compare::<true>(width, alpha);
            compare::<false>(width, alpha);
        }
    }
}

fn make_yuv420_gradient(w: u32, h: u32) -> Vec<u8> {
    let mut buf = vec![0u8; yuv709_len(w, h)];
    let (uw, uh) = (w as usize, h as usize);
    let y_len = uw * uh;
    let uvw = uw / 2;
    let uvh = uh / 2;
    for y in 0..uh {
        for x in 0..uw {
            let r = ((x * 255) / uw) as i32;
            let g = ((y * 255) / uh) as i32;
            let b = (((x + y) * 127) / (uw + uh)) as i32;
            let (yv, _, _) = rgb_to_yuv709(r, g, b);
            buf[y * uw + x] = yv;
        }
    }
    for cy in 0..uvh {
        for cx in 0..uvw {
            let r = ((cx * 2 * 255) / uw) as i32;
            let g = ((cy * 2 * 255) / uh) as i32;
            let b = (((cx * 2 + cy * 2) * 127) / (uw + uh)) as i32;
            let (_, uv, vv) = rgb_to_yuv709(r, g, b);
            buf[y_len + cy * uvw + cx] = uv;
            buf[y_len + uvw * uvh + cy * uvw + cx] = vv;
        }
    }
    buf
}

fn gpu_render_yuv420(scene: &Scene, clips: &HashMap<String, CpuFrame>) -> Vec<u8> {
    let mut r = crate::render::new_renderer(scene.width, scene.height).unwrap();
    for (id, frame) in clips {
        match frame.order {
            Order::Yuv420 => r.upload_video_yuv420(id, frame.width, frame.height, &frame.pixels),
            Order::Rgba | Order::Bgra => r.upload_video(
                id,
                frame.width,
                frame.height,
                &frame.pixels,
                frame.order == Order::Bgra,
            ),
        }
    }
    r.render(scene);
    let buf = r.yuv420_buffer();
    let sub = r.copy_output_yuv420_to(&buf);
    let (tx, rx) = std::sync::mpsc::channel();
    buf.slice(..)
        .map_async(edit_render::wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
    let _ = r.device().poll(edit_render::wgpu::PollType::Wait {
        submission_index: Some(sub),
        timeout: Some(std::time::Duration::from_secs(5)),
    });
    rx.recv_timeout(std::time::Duration::from_secs(5))
        .unwrap()
        .unwrap();
    let view = buf.slice(..).get_mapped_range().unwrap();
    let out = view.to_vec();
    drop(view);
    buf.unmap();
    out
}

#[track_caller]
fn check_picture(cpu: &mut CpuCompositor, scene: &Scene, clips: &HashMap<String, CpuFrame>) {
    let (w, h) = (scene.width, scene.height);
    assert_eq!(fallback_reason(scene, clips, w, h, false), None);
    let mut actual = Vec::new();
    cpu.compose(scene, clips, &mut actual).unwrap();
    let reference = gpu_render_yuv420(scene, clips);
    assert_eq!(actual.len(), reference.len());
    let y = (w * h) as usize;
    for (plane, range) in [
        ("Y", 0..y),
        ("U", y..y + y / 4),
        ("V", y + y / 4..actual.len()),
    ] {
        let mae = actual[range.clone()]
            .iter()
            .zip(&reference[range.clone()])
            .map(|(&a, &b)| f64::from(a.abs_diff(b)))
            .sum::<f64>()
            / range.len() as f64;
        assert!(mae < 1.5, "{plane} mean error {mae:.3}");
    }
}

#[test]
fn only_a_single_unchanged_layer_at_native_size_can_skip_rendering() {
    let src = CpuFrame {
        width: 16,
        height: 8,
        order: Order::Yuv420,
        pixels: make_yuv420_gradient(16, 8),
    };
    assert_eq!(src.native_planes(16, 8), Some(src.pixels.as_slice()));
    assert_eq!(src.native_planes(8, 4), None);
    let mut scene = Scene {
        width: 16,
        height: 8,
        layers: vec![Layer::Video {
            clip: "clip".into(),
            media: "m".into(),
            source_time: 0.0,
            transform: Default::default(),
            opacity: 1.0,
            crop: Default::default(),
            frame: None,
            blend: Default::default(),
            stacked: false,
            media_size: [16, 8],
            masks: vec![],
        }],
    };
    assert_eq!(passthrough_clip(&scene), Some("clip"));
    scene.layers.push(Layer::Adjustment {
        grade: Grade {
            grain: 0.1,
            ..Default::default()
        },
        opacity: 1.0,
        shake: Default::default(),
        glitch: Default::default(),
        blur: Default::default(),
    });
    assert_eq!(passthrough_clip(&scene), None);
    let clips = HashMap::from([("clip".into(), src)]);
    assert_eq!(
        fallback_reason(&scene, &clips, 16, 8, false),
        Some("adj_grade_fx")
    );
    scene.layers.pop();
    if let Layer::Video { transform, .. } = &mut scene.layers[0] {
        transform.rotation = 3.0;
    }
    assert_eq!(passthrough_clip(&scene), None);
    assert_eq!(
        fallback_reason(&scene, &clips, 16, 8, false),
        Some("video_rotation")
    );
}

#[test]
fn solid_gradients_match_the_preview_in_both_directions_and_during_fades() {
    let (width, height) = (320, 180);
    let mut cpu = CpuCompositor::new(width, height);
    let clips = HashMap::new();
    for (from, to, opacity) in [(0.3, 0.42, 1.0), (0.85, 0.2, 0.6), (0.3, 0.33, 0.0)] {
        let scene = Scene {
            width,
            height,
            layers: vec![
                Layer::Solid {
                    color: Rgba([0.92, 0.33, 0.1, 1.0]),
                    opacity: 1.0,
                    gradient: None,
                },
                Layer::Solid {
                    color: Rgba([0.1, 0.38, 0.9, 0.75]),
                    opacity,
                    gradient: Some(edit_core::Gradient { from, to }),
                },
            ],
        };
        assert_eq!(fallback_reason(&scene, &clips, width, height, false), None);
        let mut actual = Vec::new();
        cpu.compose(&scene, &clips, &mut actual).unwrap();
        let expected = gpu_render_yuv420(&scene, &clips);
        assert_eq!(actual.len(), expected.len());
        let worst = actual
            .iter()
            .zip(expected)
            .map(|(a, b)| a.abs_diff(b))
            .max()
            .unwrap();
        assert!(
            worst <= 2,
            "gradient {from} to {to} at {opacity}, worst {worst}"
        );
    }
    let scene = Scene {
        width,
        height,
        layers: vec![Layer::Solid {
            color: Rgba([1.0; 4]),
            opacity: 1.0,
            gradient: Some(edit_core::Gradient { from: 0.5, to: 0.5 }),
        }],
    };
    assert_eq!(
        fallback_reason(&scene, &clips, width, height, false),
        Some("solid_gradient")
    );
}

fn footage(width: u32, height: u32) -> Layer {
    Layer::Video {
        clip: "v".into(),
        media: "m".into(),
        source_time: 0.0,
        transform: Default::default(),
        opacity: 1.0,
        crop: Default::default(),
        frame: None,
        blend: Default::default(),
        stacked: false,
        media_size: [width, height],
        masks: vec![],
    }
}

fn adjustment_with_blur(blur: Blur) -> Layer {
    Layer::Adjustment {
        grade: Default::default(),
        shake: Default::default(),
        glitch: Default::default(),
        blur,
        opacity: 1.0,
    }
}

#[test]
fn source_masks_follow_the_footage_and_leave_its_next_use_untouched() {
    use edit_core::{BlurPurpose, MediaMask};
    let (width, height) = (384, 216);
    let (sw, sh) = (256, 144);
    let mut pixels = vec![128; yuv709_len(sw, sh)];
    // A high-contrast striped logo in the middle of the source.
    for row in pixels[..256 * 144]
        .as_chunks_mut::<256>()
        .0
        .iter_mut()
        .skip(52)
        .take(40)
    {
        for (i, pixel) in row[96..160].iter_mut().enumerate() {
            *pixel = if i % 4 < 2 { 32 } else { 224 };
        }
    }
    let clips = HashMap::from([(
        "v".into(),
        CpuFrame {
            width: sw,
            height: sh,
            order: Order::Yuv420,
            pixels: pixels.clone(),
        },
    )]);
    let logo = MediaMask {
        x: 0.25,
        y: 0.25,
        width: 0.5,
        height: 0.5,
        radius: 12.,
        feather: 5.,
        shape: BlurShape::Rect,
        purpose: Some(BlurPurpose::Logo),
        ..Default::default()
    };
    let mut scene = Scene {
        width,
        height,
        layers: vec![footage(sw, sh)],
    };
    let mut cpu = CpuCompositor::new(width, height);
    for masks in [
        vec![logo],
        vec![
            logo,
            MediaMask {
                x: 0.0,
                shape: BlurShape::Ellipse,
                ..logo
            },
        ],
    ] {
        if let Layer::Video {
            transform,
            crop,
            masks: active,
            ..
        } = &mut scene.layers[0]
        {
            *active = masks;
            transform.x = 16.;
            transform.y = -6.;
            transform.scale = 1.1;
            crop.left = 0.08;
        }
        check_picture(&mut cpu, &scene, &clips);
        let mut out = Vec::new();
        cpu.compose(&scene, &clips, &mut out).unwrap();
        for row in out.as_chunks::<384>().0.iter().skip(94).take(16) {
            assert!(row[192..224].iter().all(|y| y.abs_diff(128) <= 4));
        }
        assert_eq!(clips["v"].pixels, pixels);
    }
    // Even one unsupported mask sends the full scene through the preview.
    for unsupported in [
        MediaMask {
            radius: f32::MAX,
            ..logo
        },
        MediaMask {
            mosaic: 12.,
            ..logo
        },
        MediaMask {
            style: BlurStyle::Smooth,
            ..logo
        },
        MediaMask {
            purpose: Some(BlurPurpose::Face),
            ..logo
        },
        MediaMask {
            purpose: None,
            ..logo
        },
    ] {
        if let Layer::Video { masks, .. } = &mut scene.layers[0] {
            *masks = vec![logo, unsupported];
        }
        assert_eq!(
            fallback_reason(&scene, &clips, width, height, false),
            Some("video_masks")
        );
    }
    if let Layer::Video {
        media_size, masks, ..
    } = &mut scene.layers[0]
    {
        *masks = vec![logo];
        *media_size = [sw * 2, sh * 2];
    }
    assert_eq!(
        fallback_reason(&scene, &clips, width, height, false),
        Some("video_masks")
    );
    scene.layers[0] = footage(sw, sh);
    check_picture(&mut cpu, &scene, &clips);
}

#[test]
fn a_mosaic_uses_the_previews_prefilter_before_pixelating() {
    let scene = Scene {
        width: 320,
        height: 180,
        layers: vec![adjustment_with_blur(Blur {
            mosaic: 32.0,
            ..Default::default()
        })],
    };
    assert_eq!(
        fallback_reason(&scene, &HashMap::new(), 320, 180, false),
        Some("adj_mosaic")
    );
}

#[test]
fn very_wide_blurs_keep_the_previews_bounded_sample_count() {
    for (width, radius) in [(15.0, 65.0), (0.0, 129.0), (0.0, f32::MAX)] {
        let scene = Scene {
            width: 320,
            height: 180,
            layers: vec![adjustment_with_blur(Blur {
                width,
                height: 24.0,
                radius,
                ..Default::default()
            })],
        };
        assert_eq!(
            fallback_reason(&scene, &HashMap::new(), 320, 180, false),
            Some("adj_blur_radius")
        );
    }
}

#[test]
fn a_smooth_fill_without_a_feather_uses_the_preview_width() {
    for (h, feather) in [(180, 8.0), (540, 16.0), (1080, 32.0)] {
        let mut scratch = blur::Scratch::default();
        let blur = Blur {
            style: BlurStyle::Smooth,
            width: 80.0,
            height: 42.0,
            ..Default::default()
        };
        let mut implicit = make_yuv420_gradient(160, h);
        let mut explicit = implicit.clone();
        scratch.apply(&mut implicit, [160, h], &blur, 1.0);
        scratch.apply(&mut explicit, [160, h], &Blur { feather, ..blur }, 1.0);
        assert!(implicit == explicit, "default feather at {h}p");
    }
}

#[test]
fn a_smooth_fill_samples_the_same_border_rows_as_the_preview() {
    let (width, height) = (320, 180);
    let mut pixels = vec![128; yuv709_len(width, height)];
    // Fine horizontal stripes distinguish the preview's horizontal prefilter
    // from one that also samples rows above and below the clean border.
    for (y, row) in pixels[..320 * 180]
        .as_chunks_mut::<320>()
        .0
        .iter_mut()
        .enumerate()
    {
        row.fill(if y % 5 < 2 { 220 } else { 32 });
    }
    let clips = HashMap::from([(
        "v".into(),
        CpuFrame {
            width,
            height,
            order: Order::Yuv420,
            pixels,
        },
    )]);
    let mut cpu = CpuCompositor::new(width, height);
    for shape in [BlurShape::Ellipse, BlurShape::Rect] {
        let scene = Scene {
            width,
            height,
            layers: vec![
                footage(width, height),
                adjustment_with_blur(Blur {
                    style: BlurStyle::Smooth,
                    shape,
                    width: 192.0,
                    height: 96.0,
                    x: 12.0,
                    y: -3.0,
                    feather: 8.0,
                    ..Default::default()
                }),
            ],
        };
        check_picture(&mut cpu, &scene, &clips);
    }
}

#[test]
fn desaturation_and_moving_vignettes_match_the_preview_through_a_dissolve() {
    let (width, height) = (320, 180);
    let source = CpuFrame {
        width,
        height,
        order: Order::Yuv420,
        pixels: make_yuv420_gradient(width, height),
    };
    let clips = HashMap::from([("v".into(), source)]);
    let mut cpu = CpuCompositor::new(width, height);
    for (vignette, saturation, opacity, x) in [
        (0.3, -0.6, 1.0, 0.0),
        (0.3, -0.6, 0.4, -35.0),
        (0.7, 0.0, 0.75, 120.0),
        (0.0, -0.5, 1.0, 0.0),
        (0.0, -1.0, 1.0, 0.0),
    ] {
        let scene = Scene {
            width,
            height,
            layers: vec![
                footage(width, height),
                Layer::Adjustment {
                    grade: Grade {
                        vignette,
                        saturation,
                        vignette_x: x,
                        vignette_y: -24.0,
                        vignette_aspect: 0.75,
                        ..Default::default()
                    },
                    opacity,
                    shake: Default::default(),
                    glitch: Default::default(),
                    blur: Default::default(),
                },
            ],
        };
        check_picture(&mut cpu, &scene, &clips);
    }
}

#[test]
fn large_titles_evict_old_sprites_before_filling_the_entry_limit() {
    let mut cpu = CpuCompositor::new(1920, 1080);
    for index in 0..10 {
        let sprite = TextSprite {
            w: 1920,
            h: 1080,
            last_used: index,
            ..Default::default()
        };
        cpu.insert_sprite(index, sprite);
        assert!(cpu.sprites.len() <= 4);
    }
    assert!(cpu.sprites.contains_key(&9));
    assert!(!cpu.sprites.contains_key(&0));
    let large = TextSprite {
        w: 4096,
        h: 2160,
        last_used: 10,
        ..Default::default()
    };
    cpu.insert_sprite(10, large);
    assert_eq!(cpu.sprites.len(), 1);
}

#[test]
fn cpu_compositor_matches_gpu_renderer_across_video_grade_blur_and_text() {
    let (w, h) = (320u32, 180u32);
    let mut clips = HashMap::new();
    clips.insert(
        "c1".to_owned(),
        CpuFrame {
            width: w,
            height: h,
            order: Order::Yuv420,
            pixels: make_yuv420_gradient(w, h),
        },
    );
    let scene = Scene {
        width: w,
        height: h,
        layers: vec![
            Layer::Video {
                clip: "c1".into(),
                media: "m1".into(),
                source_time: 0.0,
                transform: Transform::default(),
                opacity: 1.0,
                crop: Crop::default(),
                frame: None,
                blend: BlendMode::Normal,
                stacked: false,
                media_size: [w, h],
                masks: Vec::new(),
            },
            Layer::Adjustment {
                grade: Grade {
                    exposure: 0.25,
                    contrast: 0.15,
                    saturation: -0.2,
                    temperature: 0.15,
                    vignette: 0.35,
                    vignette_x: 56.0,
                    vignette_y: -22.0,
                    vignette_aspect: 0.8,
                    ..Grade::default()
                },
                shake: Default::default(),
                glitch: Default::default(),
                blur: Blur {
                    radius: 10.0,
                    x: 20.0,
                    y: -10.0,
                    width: 80.0,
                    height: 60.0,
                    feather: 8.0,
                    ..Blur::default()
                },
                opacity: 1.0,
            },
            Layer::Text {
                clip: "t1".into(),
                text: "PARITY CHECK".into(),
                style: TextStyle::default(),
                transform: Transform::default(),
                animation: TextAnimation::default(),
                local_frame: 5.0,
                opacity: 1.0,
                shown_glyphs: None,
            },
        ],
    };
    check_picture(&mut CpuCompositor::new(w, h), &scene, &clips);
}

#[test]
fn stacked_rgb_chroma_counts_transparent_and_uncovered_pixels() {
    for order in [Order::Bgra, Order::Rgba] {
        let red = if order == Order::Bgra {
            [0, 0, 255, 255]
        } else {
            [255, 0, 0, 255]
        };
        // Either mask out three pixels or move them off the canvas.
        for shift in [0.0, 1.0] {
            let mut pixels = red.repeat(4);
            pixels.extend([255; 4]);
            pixels.extend([if shift == 0.0 { 0 } else { 255 }; 12]);
            let src = CpuFrame {
                width: 2,
                height: 4,
                order,
                pixels,
            };
            let transform = Transform {
                x: shift,
                y: shift,
                ..Transform::default()
            };
            for (opacity, bg, expected) in [
                (1.0, [128, 128], [122, 156]),
                (1.0, [88, 160], [92, 180]),
                (0.5, [88, 160], [90, 170]),
            ] {
                let mut out = [96, 96, 96, 96, bg[0], bg[1]];
                blend_stacked_video(&mut out, 2, 2, &src, &transform, opacity, &Crop::default());
                assert_eq!(out[4..], expected);
            }
        }
    }
}

#[test]
fn cpu_compositor_matches_gpu_renderer_on_stacked_alpha_graphics() {
    let (w, h) = (320u32, 180u32);
    let (uw, uh) = (w as usize, h as usize);
    let bg = make_yuv420_gradient(w, h);
    // Build a stacked-alpha YUV420 graphic (320x360): top half premultiplied colour, bottom half TV alpha.
    let sh = h * 2;
    let suh = sh as usize;
    let sy_len = uw * suh;
    let suvw = uw / 2;
    let suvh = suh / 2;
    let mut stacked = vec![16u8; yuv709_len(w, sh)];
    stacked[sy_len..].fill(128);
    for y in 0..uh {
        for x in 0..uw {
            let alpha = if (60..260).contains(&x) && (40..140).contains(&y) {
                if (80..240).contains(&x) && (60..120).contains(&y) {
                    255i32
                } else {
                    128i32
                }
            } else {
                0i32
            };
            // Premultiplied warm orange overlay
            let r = (240 * alpha) / 255;
            let g = (110 * alpha) / 255;
            let b = (30 * alpha) / 255;
            let (fy, _, _) = rgb_to_yuv709(r, g, b);
            let ya = (16 + (219 * alpha + 127) / 255) as u8;
            stacked[y * uw + x] = fy;
            stacked[(uh + y) * uw + x] = ya;
        }
    }
    for cy in 0..(uh / 2) {
        for cx in 0..suvw {
            let x = cx * 2;
            let y = cy * 2;
            let alpha = if (60..260).contains(&x) && (40..140).contains(&y) {
                if (80..240).contains(&x) && (60..120).contains(&y) {
                    255i32
                } else {
                    128i32
                }
            } else {
                0i32
            };
            let r = (240 * alpha) / 255;
            let g = (110 * alpha) / 255;
            let b = (30 * alpha) / 255;
            let (_, fu, fv) = rgb_to_yuv709(r, g, b);
            stacked[sy_len + cy * suvw + cx] = fu;
            stacked[sy_len + suvw * suvh + cy * suvw + cx] = fv;
        }
    }
    let mut clips = HashMap::new();
    clips.insert(
        "bg".to_owned(),
        CpuFrame {
            width: w,
            height: h,
            order: Order::Yuv420,
            pixels: bg,
        },
    );
    clips.insert(
        "fx".to_owned(),
        CpuFrame {
            width: w,
            height: sh,
            order: Order::Yuv420,
            pixels: stacked,
        },
    );
    let scene = Scene {
        width: w,
        height: h,
        layers: vec![
            Layer::Video {
                clip: "bg".into(),
                media: "m1".into(),
                source_time: 0.0,
                transform: Transform::default(),
                opacity: 1.0,
                crop: Crop::default(),
                frame: None,
                blend: BlendMode::Normal,
                stacked: false,
                media_size: [w, h],
                masks: Vec::new(),
            },
            Layer::Video {
                clip: "fx".into(),
                media: "m2".into(),
                source_time: 0.0,
                transform: Transform::default(),
                opacity: 0.9,
                crop: Crop::default(),
                frame: None,
                blend: BlendMode::Normal,
                stacked: true,
                media_size: [w, h],
                masks: Vec::new(),
            },
        ],
    };
    check_picture(&mut CpuCompositor::new(w, h), &scene, &clips);
}

#[test]
fn cpu_compositor_matches_gpu_renderer_on_scaled_video_smooth_blur_and_fading_text() {
    let (w, h) = (320, 180);
    let (sw, sh) = (212, 120); // ~1.5x upscale like 720p -> 1080p
    let mut clips = HashMap::new();
    clips.insert(
        "v1".to_owned(),
        CpuFrame {
            width: sw,
            height: sh,
            order: Order::Yuv420,
            pixels: make_yuv420_gradient(sw, sh),
        },
    );
    let scene = Scene {
        width: w,
        height: h,
        layers: vec![
            Layer::Video {
                clip: "v1".into(),
                media: "m1".into(),
                source_time: 0.0,
                transform: Transform {
                    x: -24.0,
                    y: 12.0,
                    scale: 1.2,
                    ..Transform::default()
                },
                opacity: 1.0,
                crop: Crop::default(),
                frame: None,
                blend: BlendMode::Normal,
                stacked: false,
                media_size: [sw, sh],
                masks: Vec::new(),
            },
            Layer::Adjustment {
                grade: Grade::default(),
                shake: Default::default(),
                glitch: Default::default(),
                blur: Blur {
                    radius: 20.0,
                    x: 20.0,
                    y: -10.0,
                    width: 70.0,
                    height: 50.0,
                    feather: 12.0,
                    shape: BlurShape::Ellipse,
                    style: BlurStyle::Smooth,
                    mosaic: 0.0,
                    purpose: None,
                },
                opacity: 1.0,
            },
            Layer::Text {
                clip: "t1".into(),
                text: "FADING CAPTION".into(),
                style: TextStyle::default(),
                transform: Transform {
                    x: 0.0,
                    y: 45.0,
                    ..Transform::default()
                },
                animation: TextAnimation::default(),
                local_frame: 0.0,
                opacity: 0.5,
                shown_glyphs: None,
            },
        ],
    };
    check_picture(&mut CpuCompositor::new(w, h), &scene, &clips);
}

#[test]
fn transparent_rgb_never_tints_a_neighbouring_pixel() {
    // Each pair has a red pixel beside a transparent blue one. Moving the
    // image an odd number of pixels also tests partially covered chroma.
    let (width, height) = (16, 4);
    for order in [Order::Rgba, Order::Bgra] {
        let mut pixels = [255u8, 0, 0, 255, 0, 0, 255, 0].repeat(32);
        if order == Order::Bgra {
            for pixel in pixels.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
        }
        let clips = HashMap::from([(
            "clip".into(),
            CpuFrame {
                width,
                height,
                order,
                pixels,
            },
        )]);
        let mut cpu = CpuCompositor::new(width, height);
        for x in [0.0, 1.0, 2.0] {
            let scene = Scene {
                width,
                height,
                layers: vec![Layer::Video {
                    clip: "clip".into(),
                    media: "still".into(),
                    source_time: 0.0,
                    transform: Transform {
                        x,
                        ..Default::default()
                    },
                    opacity: 1.0,
                    crop: Crop::default(),
                    frame: None,
                    blend: BlendMode::Normal,
                    stacked: false,
                    media_size: [width, height],
                    masks: vec![],
                }],
            };
            let mut actual = Vec::new();
            cpu.compose(&scene, &clips, &mut actual).unwrap();
            let expected = gpu_render_yuv420(&scene, &clips);
            for (i, (a, b)) in actual.iter().zip(&expected).enumerate() {
                assert!(
                    a.abs_diff(*b) <= 2,
                    "{order:?} offset {x}, byte {i}: {a} vs {b}"
                );
            }
        }
    }
}

#[test]
fn cpu_compositor_matches_gpu_renderer_on_scaled_bgra_and_rgba_overlays() {
    let (w, h) = (320u32, 180u32);
    let (sw, sh) = (212u32, 120u32); // 720p -> 1080p aspect ratio
    let mut bgra = Vec::with_capacity((sw * sh * 4) as usize);
    for y in 0..sh {
        for x in 0..sw {
            let r = ((x * 255) / sw) as u8;
            let g = ((y * 255) / sh) as u8;
            let b = (((x + y) * 127) / (sw + sh)) as u8;
            bgra.extend_from_slice(&[b, g, r, 255]);
        }
    }
    let (ow, oh) = (96u32, 64u32);
    let mut rgba = Vec::with_capacity((ow * oh * 4) as usize);
    for y in 0..oh {
        for x in 0..ow {
            let r = 220u8;
            let g = ((x * 200) / ow) as u8;
            let b = 40u8;
            let a = if (10..86).contains(&x) && (8..56).contains(&y) {
                180u8
            } else {
                0u8
            };
            rgba.extend_from_slice(&[r, g, b, a]);
        }
    }
    let mut clips = HashMap::new();
    clips.insert(
        "bg".to_owned(),
        CpuFrame {
            width: sw,
            height: sh,
            order: Order::Bgra,
            pixels: bgra,
        },
    );
    clips.insert(
        "ov".to_owned(),
        CpuFrame {
            width: ow,
            height: oh,
            order: Order::Rgba,
            pixels: rgba,
        },
    );
    let scene = Scene {
        width: w,
        height: h,
        layers: vec![
            Layer::Video {
                clip: "bg".into(),
                media: "m1".into(),
                source_time: 0.0,
                transform: Transform {
                    x: -17.0,
                    y: 9.0,
                    scale: 1.15,
                    ..Transform::default()
                },
                opacity: 1.0,
                crop: Crop {
                    left: 0.05,
                    right: 0.03,
                    top: 0.02,
                    bottom: 0.04,
                },
                frame: None,
                blend: BlendMode::Normal,
                stacked: false,
                media_size: [sw, sh],
                masks: Vec::new(),
            },
            Layer::Video {
                clip: "ov".into(),
                media: "m2".into(),
                source_time: 0.0,
                transform: Transform {
                    x: 31.0,
                    y: -15.0,
                    scale: 0.65,
                    ..Transform::default()
                },
                opacity: 0.85,
                crop: Crop::default(),
                frame: None,
                blend: BlendMode::Normal,
                stacked: false,
                media_size: [ow, oh],
                masks: Vec::new(),
            },
        ],
    };
    check_picture(&mut CpuCompositor::new(w, h), &scene, &clips);
}
