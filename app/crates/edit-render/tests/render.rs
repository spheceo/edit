//! Renders real frames on the local GPU. Writes PNGs to target/render-tests for eyeballing.

use edit_core::*;
use edit_render::{text::BUNDLED_FONTS, Renderer};

#[test]
#[allow(clippy::unwrap_used)]
fn evidence_multiply_preserves_black_type_and_screen_adds_light() {
    let Some(mut r) = renderer(32, 32) else {
        return;
    };
    let ink: Vec<u8> = (0..32)
        .flat_map(|_| {
            (0..64).flat_map(|x| {
                if x < 32 {
                    [255, 0, 0, 255]
                } else {
                    [0, 0, 0, 255]
                }
            })
        })
        .collect();
    r.upload_video_rgba("ink", 64, 32, &ink);
    let overlay = Layer::Video {
        clip: "ink".into(),
        media: "ink".into(),
        source_time: 0.0,
        transform: Transform {
            scale: 2.0,
            ..Default::default()
        },
        opacity: 1.0,
        crop: Default::default(),
        frame: None,
        blend: BlendMode::Multiply,
        stacked: false,
        media_size: [1, 1],
        masks: Vec::new(),
    };
    let mut scene = Scene {
        width: 32,
        height: 32,
        layers: vec![
            Layer::Solid {
                color: Rgba([0.5, 0.5, 0.5, 1.0]),
                opacity: 1.0,
                gradient: None,
            },
            overlay,
        ],
    };
    r.render(&scene);
    let pixels = r.read_output().unwrap();
    let red = &pixels[(16 * 32 + 4) * 4..][..4];
    let black = &pixels[(16 * 32 + 28) * 4..][..4];
    assert!(
        (i32::from(red[0]) - 128).abs() < 3 && red[1] < 3 && red[2] < 3,
        "red={red:?}"
    );
    assert!(black[0] < 3 && black[1] < 3 && black[2] < 3);
    if let Layer::Video { blend, .. } = &mut scene.layers[1] {
        *blend = BlendMode::Screen;
    }
    r.render(&scene);
    let pixels = r.read_output().unwrap();
    let lit = &pixels[(16 * 32 + 4) * 4..][..4];
    assert!(lit[0] > 250 && (i32::from(lit[1]) - 128).abs() < 3);
}

#[test]
#[allow(clippy::unwrap_used)]
fn a_media_mask_blurs_the_source_before_a_zoomed_clip_scales_it() {
    let Some(mut r) = renderer(64, 64) else {
        return;
    };
    let mut frame = Vec::new();
    for _y in 0..64 {
        for x in 0..64 {
            frame.extend(if x < 32 {
                [255, 0, 0, 255]
            } else {
                [0, 0, 255, 255]
            });
        }
    }
    r.upload_video_rgba("m", 64, 64, &frame);
    let layer = |masks: Vec<MediaMask>| Layer::Video {
        clip: "c".into(),
        media: "m".into(),
        source_time: 0.0,
        transform: Transform {
            scale: 2.0,
            ..Default::default()
        },
        opacity: 1.0,
        crop: Default::default(),
        frame: None,
        blend: BlendMode::Normal,
        stacked: false,
        media_size: [64, 64],
        masks,
    };
    let scene = |masks| Scene {
        width: 64,
        height: 64,
        layers: vec![layer(masks)],
    };
    r.render(&scene(Vec::new()));
    let unmasked = r.read_output().unwrap();
    r.render(&scene(vec![MediaMask {
        x: 0.5,
        y: 0.0,
        width: 0.5,
        height: 1.0,
        radius: 8.0,
        shape: BlurShape::Rect,
        ..Default::default()
    }]));
    let masked = r.read_output().unwrap();
    let at = |pixels: &[u8], x: u32| {
        let index = (32 * 64 + x) as usize * 4;
        [
            pixels[index],
            pixels[index + 1],
            pixels[index + 2],
            pixels[index + 3],
        ]
    };
    assert_eq!(at(&unmasked, 34)[0], 0, "unmasked zoomed blue stays sharp");
    assert!(
        at(&masked, 34)[0] > 20,
        "the mask blurs red into the zoomed blue half: {:?}",
        at(&masked, 34)
    );
    assert_eq!(
        at(&masked, 28),
        [255, 0, 0, 255],
        "outside the mask stays sharp"
    );
}

#[test]
#[allow(clippy::unwrap_used)]
fn rounded_photo_corners_leave_the_background_visible() {
    let Some(mut r) = renderer(64, 64) else {
        return;
    };
    r.upload_video_rgba("picture", 1, 1, &[255, 255, 255, 255]);
    let scene = Scene {
        width: 64,
        height: 64,
        layers: vec![
            Layer::Solid {
                color: Rgba([0.0, 0.0, 1.0, 1.0]),
                opacity: 1.0,
                gradient: None,
            },
            Layer::Video {
                clip: "picture".into(),
                media: "picture".into(),
                source_time: 0.0,
                transform: Transform::default(),
                opacity: 1.0,
                crop: Default::default(),
                blend: BlendMode::Normal,
                stacked: false,
                media_size: [1, 1],
                masks: Vec::new(),
                frame: Some(PhotoFrame {
                    width: 0.0,
                    color: Rgba::WHITE,
                    shadow: 0.0,
                    radius: 18.0,
                    glow: 0.0,
                }),
            },
        ],
    };
    r.render(&scene);
    let pixels = r.read_output().unwrap();
    assert_eq!(&pixels[..4], &[0, 0, 255, 255]);
    assert_eq!(&pixels[(32 * 64 + 32) * 4..][..4], &[255, 255, 255, 255]);
}

/// One GPU device for every test, as the engine shares one on Linux (its
/// render.rs `gpu`): NVIDIA's driver deadlocked with tests' devices made and
/// destroyed side by side; and Vulkan or Metal only, no debug labels.
fn shared_gpu() -> Option<(wgpu::Device, wgpu::Queue)> {
    static SHARED: std::sync::OnceLock<Option<(wgpu::Device, wgpu::Queue)>> =
        std::sync::OnceLock::new();
    SHARED
        .get_or_init(|| {
            let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
            descriptor.backends = wgpu::Backends::PRIMARY;
            descriptor.flags.remove(wgpu::InstanceFlags::DEBUG);
            let instance = wgpu::Instance::new(descriptor);
            let adapter =
                pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::HighPerformance,
                    ..Default::default()
                }))
                .ok()?;
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()
        })
        .clone()
}

// A test helper: failing here should fail the test.
#[allow(clippy::unwrap_used)]
fn renderer(width: u32, height: u32) -> Option<Renderer> {
    let (device, queue) = shared_gpu()?;
    let mut renderer = Renderer::new(device, queue, width, height);
    for (family, weight, file) in BUNDLED_FONTS {
        let bytes = edit_render::text::bundled_font_bytes(file).unwrap();
        renderer.fonts_mut().add(family, *weight, bytes).unwrap();
    }
    Some(renderer)
}

// A test helper: failing here should fail the test.
#[allow(clippy::unwrap_used)]
fn save(name: &str, width: u32, height: u32, pixels: &[u8]) {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/render-tests");
    std::fs::create_dir_all(&dir).unwrap();
    let file = std::fs::File::create(dir.join(name)).unwrap();
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .unwrap()
        .write_image_data(pixels)
        .unwrap();
}

#[test]
fn keeps_uniforms_independent_beyond_512_draws() {
    let Some(mut renderer) = renderer(1200, 2) else {
        return;
    };
    renderer.upload_video_rgba("red", 1, 1, &[255, 0, 0, 255]);
    renderer.upload_video_rgba("blue", 1, 1, &[0, 0, 255, 255]);
    let scene = Scene {
        width: 1200,
        height: 2,
        layers: (0..600)
            .map(|index| Layer::Video {
                clip: format!("c{index}"),
                media: if index % 2 == 0 { "red" } else { "blue" }.into(),
                source_time: 0.0,
                transform: Transform {
                    x: -599.0 + index as f32 * 2.0,
                    ..Default::default()
                },
                opacity: 1.0,
                crop: Default::default(),
                frame: None,
                blend: Default::default(),
                stacked: false,
                media_size: [1, 1],
                masks: Vec::new(),
            })
            .collect(),
    };
    renderer.render(&scene);
    let pixels = renderer.read_output().unwrap();
    for index in 0..600 {
        let pixel = &pixels[index * 8..index * 8 + 4];
        let expected = if index % 2 == 0 {
            [255, 0, 0, 255]
        } else {
            [0, 0, 255, 255]
        };
        assert_eq!(pixel, expected, "draw {index}");
    }
}

#[test]
fn renders_gradient_glowing_title_and_grade() {
    let (w, h) = (960, 540);
    let Some(mut renderer) = renderer(w, h) else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    // A fake "video" frame: horizontal gradient.
    let mut frame = vec![0_u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            frame[i] = (x * 255 / w) as u8;
            frame[i + 1] = 40;
            frame[i + 2] = (y * 255 / h) as u8;
            frame[i + 3] = 255;
        }
    }
    renderer.upload_video_rgba("m1", w, h, &frame);
    let style = TextStyle {
        size: 110.0,
        weight: 900,
        glow: Glow {
            enabled: true,
            color: Some(Rgba([1.0, 0.3, 0.7, 1.0])),
            radius: 30.0,
            strength: 0.6,
        },
        ..TextStyle::default()
    };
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
                crop: Default::default(),
                frame: None,
                blend: Default::default(),
                stacked: false,
                media_size: [1, 1],
                masks: Vec::new(),
            },
            Layer::Adjustment {
                grade: Grade {
                    exposure: -0.5,
                    contrast: 0.2,
                    saturation: -0.3,
                    temperature: 0.0,
                    vignette: 0.6,
                    ..Grade::default()
                },
                shake: Default::default(),
                glitch: Default::default(),
                blur: Default::default(),
                opacity: 1.0,
            },
            Layer::Text {
                clip: "t1".into(),
                text: "Edit\nglow".into(),
                style,
                transform: Transform {
                    x: 0.0,
                    y: 0.0,
                    scale: 1.0,
                    rotation: -4.0,
                    shake: 0.0,
                },
                animation: TextAnimation {
                    preset: TextPreset::Rise,
                    duration: 12.0,
                    stagger: 2.0,
                },
                local_frame: 9.0,
                opacity: 1.0,
                shown_glyphs: None,
            },
        ],
    };
    renderer.render(&scene);
    let pixels = renderer.read_output().unwrap();
    assert_eq!(pixels.len(), (w * h * 4) as usize);
    save("title.png", w, h, &pixels);
    // Centre should be bright (text), a corner dark (vignette).
    let at = |x: u32, y: u32| {
        let i = ((y * w + x) * 4) as usize;
        [pixels[i], pixels[i + 1], pixels[i + 2]]
    };
    let corner = at(2, 2);
    assert!(corner.iter().all(|c| *c < 40), "corner {corner:?}");

    // Rendering the same scene twice is deterministic.
    renderer.render(&scene);
    assert_eq!(renderer.read_output().unwrap(), pixels);
}

// The in-video look (captions.ts `inVideoStyle`, Nov 18): white Gabarito Bold, no box, a soft shadow falling down; an
// intro caption the same in its speaker's colour. Saved as in_video_subtitle.png to look at.
#[test]
fn renders_in_video_subtitle_look() {
    let (w, h) = (1920, 1080);
    let Some(mut renderer) = renderer(w, h) else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let mut frame = vec![0_u8; (w * h * 4) as usize];
    for (i, px) in frame.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (
            (i as u32 % w) as f32 / w as f32,
            (i as u32 / w) as f32 / h as f32,
        );
        *px = [
            (140.0 + 90.0 * x) as u8,
            (150.0 + 60.0 * y) as u8,
            (170.0 - 60.0 * x) as u8,
            255,
        ];
    }
    renderer.upload_video_rgba("m1", w, h, &frame);
    let look = |color: Rgba| TextStyle {
        font: "Gabarito".into(),
        weight: 700,
        size: 56.0,
        color,
        line_height: 1.15,
        glow: Glow {
            enabled: false,
            color: None,
            radius: 0.0,
            strength: 0.0,
        },
        max_width: Some(1920.0 * 0.8),
        background: None,
        shadow: Some(TextShadow {
            color: Rgba([0.0, 0.0, 0.0, 1.0]),
            opacity: 0.85,
            distance: 5.0,
            angle: 180.0,
            size: 2.0,
            blur: 9.0,
        }),
        ..TextStyle::default()
    };
    let line = |clip: &str, text: &str, style: TextStyle, y: f32| Layer::Text {
        clip: clip.into(),
        text: text.into(),
        style,
        transform: Transform {
            y,
            ..Transform::default()
        },
        animation: TextAnimation::default(),
        local_frame: 0.0,
        opacity: 1.0,
        shown_glyphs: None,
    };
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
                crop: Default::default(),
                frame: None,
                blend: Default::default(),
                stacked: false,
                media_size: [1, 1],
                masks: Vec::new(),
            },
            line(
                "c2",
                "Ma'am, I need you to step out of the car right now.",
                look(Rgba([1.0, 0.85, 0.1, 1.0])),
                -200.0,
            ),
            line(
                "s1",
                "I didn't do anything, he hit me first, I swear.",
                look(Rgba::WHITE),
                432.0,
            ),
        ],
    };
    renderer.render(&scene);
    let pixels = renderer.read_output().unwrap();
    save("in_video_subtitle.png", w, h, &pixels);
    let row_brightest = |y: u32| {
        (300..1620)
            .map(|x| {
                let i = ((y * w + x) * 4) as usize;
                pixels[i] as u32 + pixels[i + 1] as u32 + pixels[i + 2] as u32
            })
            .max()
            .unwrap()
    };
    let row_darkest = |y: u32| {
        (300..1620)
            .map(|x| {
                let i = ((y * w + x) * 4) as usize;
                pixels[i] as u32 + pixels[i + 1] as u32 + pixels[i + 2] as u32
            })
            .min()
            .unwrap()
    };
    // White words drawn on the subtitle row, with no box: the band beside the words keeps the footage's brightness.
    let row = h / 2 + 432;
    assert!(
        (row - 20..row + 20).any(|y| row_brightest(y) > 740),
        "white words on the subtitle row"
    );
    assert!(
        (row - 20..row + 20).any(|y| row_darkest(y) < 200),
        "their shadow"
    );
    let side = |y: u32| {
        let i = ((y * w + 60) * 4) as usize;
        pixels[i] as u32 + pixels[i + 1] as u32 + pixels[i + 2] as u32
    };
    assert!(side(row) > 400, "no box: the footage shows beside the line");
}

#[test]
fn renders_repack_subtitle_style() {
    let (w, h) = (1920, 1080);
    let Some(mut renderer) = renderer(w, h) else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let mut frame = vec![0_u8; (w * h * 4) as usize];
    for (i, px) in frame.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (
            (i as u32 % w) as f32 / w as f32,
            (i as u32 / w) as f32 / h as f32,
        );
        *px = [
            (90.0 + 120.0 * x) as u8,
            (110.0 + 60.0 * y) as u8,
            (150.0 - 80.0 * x) as u8,
            255,
        ];
    }
    renderer.upload_video_rgba("m1", w, h, &frame);
    let style = TextStyle {
        font: "Montserrat".into(),
        weight: 600,
        size: 48.0,
        line_height: 1.15,
        max_width: Some(1920.0 * 0.8 - 24.0),
        background: Some(TextBox::default()),
        shadow: Some(TextShadow::default()),
        ..TextStyle::default()
    };
    let scene = Scene {
        width: w,
        height: h,
        layers: vec![
            Layer::Video { clip: "c1".into(), media: "m1".into(), source_time: 0.0, transform: Transform::default(), opacity: 1.0, crop: Default::default(), frame: None, blend: Default::default(), stacked: false, media_size: [1, 1], masks: Vec::new() },
            Layer::Text {
                clip: "s1".into(),
                text: "This is how a subtitle looks in Repack's house style, wrapping onto a second line when it runs long".into(),
                style,
                transform: Transform { y: 1080.0 * 0.4, ..Transform::default() },
                animation: TextAnimation::default(),
                local_frame: 0.0,
                opacity: 1.0,
                shown_glyphs: None,
            },
        ],
    };
    renderer.render(&scene);
    let pixels = renderer.read_output().unwrap();
    save("subtitle.png", w, h, &pixels);
    // The box darkens the band behind the subtitle.
    let at = |x: u32, y: u32| {
        let i = ((y * w + x) * 4) as usize;
        pixels[i] as u32 + pixels[i + 1] as u32 + pixels[i + 2] as u32
    };
    assert!(
        at(325, 1028) < at(325, 700) / 2,
        "box should darken the subtitle band"
    );
}

#[test]
fn independent_moments_of_one_source_do_not_share_a_texture() {
    let Some(mut renderer) = renderer(80, 40) else {
        return;
    };
    renderer.upload_video_rgba("left", 2, 2, &[255, 0, 0, 255].repeat(4));
    renderer.upload_video_rgba("right", 2, 2, &[0, 0, 255, 255].repeat(4));
    let layer = |clip: &str, x| Layer::Video {
        clip: clip.into(),
        media: "same-source".into(),
        source_time: 0.0,
        transform: Transform {
            x,
            scale: 0.5,
            ..Default::default()
        },
        opacity: 1.0,
        crop: Default::default(),
        frame: None,
        blend: Default::default(),
        stacked: false,
        media_size: [1, 1],
        masks: Vec::new(),
    };
    renderer.render(&Scene {
        width: 80,
        height: 40,
        layers: vec![layer("left", -20.0), layer("right", 20.0)],
    });
    let pixels = renderer.read_output().unwrap();
    let left = (20 * 80 + 20) * 4;
    let right = (20 * 80 + 60) * 4;
    assert!(pixels[left] > 240 && pixels[left + 2] < 10);
    assert!(pixels[right] < 10 && pixels[right + 2] > 240);
}

#[test]
fn crops_a_picture_and_fades_a_gradient() {
    let Some(mut renderer) = renderer(100, 40) else {
        return;
    };
    // Left half red, right half blue.
    let mut picture = Vec::new();
    for _ in 0..2 {
        picture.extend_from_slice(&[255, 0, 0, 255, 0, 0, 255, 255]);
    }
    renderer.upload_video_rgba("halves", 2, 2, &picture);
    renderer.render(&Scene {
        width: 100,
        height: 40,
        layers: vec![
            // Fit to the 40-high frame (40×40, centred), its right half cut off:
            // only red, 20 wide, still where the left half was.
            Layer::Video {
                clip: "c1".into(),
                media: "halves".into(),
                source_time: 0.0,
                transform: Transform::default(),
                opacity: 1.0,
                crop: Crop {
                    right: 0.5,
                    ..Crop::default()
                },
                frame: None,
                blend: Default::default(),
                stacked: false,
                media_size: [1, 1],
                masks: Vec::new(),
            },
            // Black, clear at 60% across, full by 90%.
            Layer::Solid {
                color: Rgba([0.0, 0.0, 0.0, 1.0]),
                opacity: 1.0,
                gradient: Some(Gradient { from: 0.6, to: 0.9 }),
            },
        ],
    });
    let pixels = renderer.read_output().unwrap();
    save("crop-gradient.png", 100, 40, &pixels);
    let at = |x: usize| {
        let i = (20 * 100 + x) * 4;
        [pixels[i], pixels[i + 1], pixels[i + 2]]
    };
    // The kept (red) half, where the left half of the picture was.
    assert!(at(40)[0] > 240 && at(40)[2] < 10, "{:?}", at(40));
    // Where the cut-off blue half was: nothing drawn.
    assert!(at(60)[2] < 10, "{:?}", at(60));
    // Clear before the gradient starts.
    assert!(at(35)[0] > 240, "{:?}", at(35));

    // Over white: untouched before 60%, darker on the way, black past 90%.
    renderer.render(&Scene {
        width: 100,
        height: 40,
        layers: vec![
            Layer::Solid {
                color: Rgba::WHITE,
                opacity: 1.0,
                gradient: None,
            },
            Layer::Solid {
                color: Rgba([0.0, 0.0, 0.0, 1.0]),
                opacity: 1.0,
                gradient: Some(Gradient { from: 0.6, to: 0.9 }),
            },
        ],
    });
    let pixels = renderer.read_output().unwrap();
    let grey = |x: usize| pixels[(20 * 100 + x) * 4];
    assert!(grey(50) > 250, "{}", grey(50));
    assert!(grey(75) > 20 && grey(75) < 235, "{}", grey(75));
    assert!(grey(95) < 5, "{}", grey(95));
}

#[test]
fn blurs_only_inside_the_region() {
    let (w, h) = (1920_u32, 1080_u32);
    let Some(mut renderer) = renderer(w, h) else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    // Busy detail everywhere: an 8 px checker over a colour gradient.
    let mut frame = vec![0_u8; (w * h * 4) as usize];
    for (i, px) in frame.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (i as u32 % w, i as u32 / w);
        let on = ((x / 8) + (y / 8)) % 2 == 0;
        let lift = if on { 150 } else { 0 };
        *px = [
            (40 + lift + x * 60 / w) as u8,
            (30 + lift + y * 60 / h) as u8,
            (70 + lift) as u8,
            255,
        ];
    }
    renderer.upload_video_rgba("m1", w, h, &frame);
    let footage = Layer::Video {
        clip: "c1".into(),
        media: "m1".into(),
        source_time: 0.0,
        transform: Transform::default(),
        opacity: 1.0,
        crop: Default::default(),
        frame: None,
        blend: Default::default(),
        stacked: false,
        media_size: [1, 1],
        masks: Vec::new(),
    };
    let word = Layer::Text {
        clip: "t1".into(),
        text: "JANE DOE".into(),
        style: TextStyle {
            size: 120.0,
            weight: 900,
            glow: Glow {
                enabled: false,
                ..Glow::default()
            },
            ..TextStyle::default()
        },
        transform: Transform {
            x: 450.0,
            y: 250.0,
            ..Transform::default()
        },
        animation: TextAnimation::default(),
        local_frame: 0.0,
        opacity: 1.0,
        shown_glyphs: None,
    };
    let adjustment = |blur: Blur| Layer::Adjustment {
        grade: Grade::default(),
        shake: Default::default(),
        glitch: Default::default(),
        blur,
        opacity: 1.0,
    };
    // A face-sized ellipse left of centre and a rounded box over the word.
    let face = Blur {
        radius: 35.0,
        x: -400.0,
        y: -100.0,
        width: 360.0,
        height: 440.0,
        feather: 24.0,
        shape: BlurShape::Ellipse,
        mosaic: 0.0,
        ..Blur::default()
    };
    let name = Blur {
        radius: 30.0,
        x: 450.0,
        y: 250.0,
        width: 640.0,
        height: 160.0,
        feather: 12.0,
        shape: BlurShape::Rect,
        mosaic: 0.0,
        ..Blur::default()
    };
    let sharp = Scene {
        width: w,
        height: h,
        layers: vec![footage.clone(), word.clone()],
    };
    renderer.render(&sharp);
    let before = renderer.read_output().unwrap();
    let blurred = Scene {
        width: w,
        height: h,
        layers: vec![footage, word, adjustment(face), adjustment(name)],
    };
    renderer.render(&blurred);
    let after = renderer.read_output().unwrap();
    save("blur.png", w, h, &after);

    // Variance of the brightness over a 32 px square centred on (cx, cy).
    let variance = |pixels: &[u8], cx: u32, cy: u32| {
        let mut values = Vec::new();
        for y in cy - 16..cy + 16 {
            for x in cx - 16..cx + 16 {
                let i = ((y * w + x) * 4) as usize;
                values.push((pixels[i] as f64 + pixels[i + 1] as f64 + pixels[i + 2] as f64) / 3.0);
            }
        }
        let mean = values.iter().sum::<f64>() / values.len() as f64;
        values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / values.len() as f64
    };
    // Inside the face's region (its centre and near its edge): smoothed away.
    let (fx, fy) = (960 - 400, 540 - 100);
    for (cx, cy) in [(fx, fy), (fx + 120, fy), (fx, fy - 160)] {
        let (sharp, soft) = (variance(&before, cx, cy), variance(&after, cx, cy));
        assert!(
            sharp > 1000.0,
            "the checker is busy at ({cx}, {cy}): {sharp}"
        );
        assert!(
            soft < sharp / 50.0,
            "blurred at ({cx}, {cy}): {soft} vs {sharp}"
        );
    }
    // The word under the rounded box: unreadable.
    let (sharp, soft) = (
        variance(&before, 960 + 450, 540 + 250),
        variance(&after, 960 + 450, 540 + 250),
    );
    assert!(
        soft < sharp / 10.0,
        "the word is blurred: {soft} vs {sharp}"
    );
    // Away from both regions (past the feather) every pixel is untouched.
    let touched = |x: u32, y: u32| {
        let (dx, dy) = (x as f32 - fx as f32, y as f32 - fy as f32);
        let in_face = (dx / (180.0 + 30.0)).powi(2) + (dy / (220.0 + 30.0)).powi(2) <= 1.0;
        let in_name =
            (x as f32 - 1410.0).abs() <= 320.0 + 16.0 && (y as f32 - 790.0).abs() <= 80.0 + 16.0;
        in_face || in_name
    };
    let mut checked = 0;
    for y in (0..h).step_by(3) {
        for x in (0..w).step_by(3) {
            if touched(x, y) {
                continue;
            }
            let i = ((y * w + x) * 4) as usize;
            assert_eq!(after[i..i + 4], before[i..i + 4], "({x}, {y}) changed");
            checked += 1;
        }
    }
    assert!(checked > 150_000);
}

/// Times compositing a busy frame (footage, B-roll, a grade and 30 boxed,
/// glowing subtitles: some 200 draws) over and over. Ignored: a measurement.
/// `cargo test -p edit-render --features bundled-fonts --test render busy -- --ignored --nocapture`
#[test]
#[ignore]
#[allow(clippy::unwrap_used)]
fn bench_busy_frames() {
    let (w, h) = (1920, 1080);
    let Some(mut renderer) = renderer(w, h) else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let picture = vec![128_u8; (w * h * 4) as usize];
    renderer.upload_video_rgba("a", w, h, &picture);
    renderer.upload_video_rgba("b", w, h, &picture);
    let mut layers = vec![
        Layer::Video {
            clip: "a".into(),
            media: "a".into(),
            source_time: 0.0,
            transform: Transform::default(),
            opacity: 1.0,
            crop: Default::default(),
            frame: None,
            blend: Default::default(),
            stacked: false,
            media_size: [1, 1],
            masks: Vec::new(),
        },
        Layer::Video {
            clip: "b".into(),
            media: "b".into(),
            source_time: 0.0,
            transform: Transform {
                scale: 0.5,
                ..Transform::default()
            },
            opacity: 1.0,
            crop: Default::default(),
            frame: None,
            blend: Default::default(),
            stacked: false,
            media_size: [1, 1],
            masks: Vec::new(),
        },
    ];
    for index in 0..30 {
        layers.push(Layer::Text {
            clip: format!("t{index}"),
            text: format!("Subtitle number {index}"),
            style: TextStyle {
                font: "Montserrat".into(),
                weight: 600,
                size: 32.0,
                background: Some(TextBox::default()),
                shadow: Some(TextShadow::default()),
                glow: Glow {
                    enabled: true,
                    ..Glow::default()
                },
                ..TextStyle::default()
            },
            transform: Transform {
                x: (index % 5) as f32 * 300.0 - 600.0,
                y: (index / 5) as f32 * 150.0 - 400.0,
                ..Transform::default()
            },
            animation: TextAnimation::default(),
            local_frame: 0.0,
            opacity: 1.0,
            shown_glyphs: None,
        });
    }
    layers.push(Layer::Adjustment {
        grade: Grade {
            contrast: 1.1,
            ..Grade::default()
        },
        shake: Default::default(),
        glitch: Default::default(),
        blur: Default::default(),
        opacity: 1.0,
    });
    let scene = Scene {
        width: w,
        height: h,
        layers,
    };
    renderer.render(&scene);
    renderer.read_output().unwrap();
    for _ in 0..3 {
        let started = std::time::Instant::now();
        for _ in 0..120 {
            renderer.render(&scene);
        }
        let submitted = started.elapsed();
        renderer.read_output().unwrap();
        eprintln!(
            "120 busy frames: {submitted:.1?} to record and submit, {:.1?} with the GPU done",
            started.elapsed()
        );
    }
}

/// A glowing, shadowed title on a flat background, animated by `animation` at `frame`.
fn title_scene(animation: TextAnimation, frame: f32, opacity: f32) -> Scene {
    let style = TextStyle {
        font: "Montserrat".into(),
        weight: 800,
        size: 120.0,
        glow: Glow {
            enabled: true,
            radius: 40.0,
            strength: 0.8,
            ..Glow::default()
        },
        shadow: Some(TextShadow::default()),
        ..TextStyle::default()
    };
    Scene {
        width: 1920,
        height: 1080,
        layers: vec![
            Layer::Solid {
                color: Rgba([0.1, 0.2, 0.4, 1.0]),
                opacity: 1.0,
                gradient: None,
            },
            Layer::Text {
                clip: "title".into(),
                text: "A fade that costs nothing".into(),
                style,
                transform: Transform::default(),
                animation,
                local_frame: frame,
                opacity,
                shown_glyphs: None,
            },
        ],
    }
}

/// A fade-in is drawn as the words' opacity (one raster, not one a frame),
/// the same picture as the still text at that opacity; a typewriter's raster
/// changes only when a glyph appears, and every frame is what a renderer
/// with nothing cached draws.
#[test]
#[allow(clippy::unwrap_used)]
fn fades_and_typewriters_rasterize_only_on_change() {
    let (w, h) = (1920, 1080);
    let Some(mut renderer) = renderer(w, h) else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let fade = TextAnimation {
        preset: TextPreset::Fade,
        duration: 12.0,
        stagger: 0.0,
    };
    let still = TextAnimation {
        preset: TextPreset::None,
        ..fade
    };
    let timed = |animation: TextAnimation, renderer: &mut Renderer| {
        let started = std::time::Instant::now();
        for frame in 0..12 {
            renderer.render(&title_scene(animation, frame as f32, 1.0));
            renderer.read_output().unwrap();
        }
        started.elapsed()
    };
    timed(still, &mut renderer);
    let (fading, standing) = (timed(fade, &mut renderer), timed(still, &mut renderer));
    eprintln!("12 frames of a fade: {fading:.1?}; of the still title: {standing:.1?}");
    // Halfway through the fade, the still title at the fade's opacity.
    renderer.render(&title_scene(fade, 6.0, 1.0));
    let faded = renderer.read_output().unwrap();
    save("fade-mid.png", w, h, &faded);
    let alpha = glyph_reveal(&fade, 6.0, 0, 120.0).0;
    renderer.render(&title_scene(still, 0.0, alpha));
    assert!(faded == renderer.read_output().unwrap(), "mid-fade differs");

    let typing = TextAnimation {
        preset: TextPreset::Typewriter,
        duration: 1.0,
        stagger: 1.5,
    };
    let mut frames = Vec::new();
    let started = std::time::Instant::now();
    for frame in 0..40 {
        renderer.render(&title_scene(typing, frame as f32 * 0.5, 1.0));
        frames.push(renderer.read_output().unwrap());
    }
    eprintln!("40 frames of a typewriter: {:.1?}", started.elapsed());
    for frame in [0, 5, 6, 13, 39] {
        let mut fresh = self::renderer(w, h).unwrap();
        fresh.render(&title_scene(typing, frame as f32 * 0.5, 1.0));
        assert!(
            frames[frame] == fresh.read_output().unwrap(),
            "typewriter frame {frame} differs from a fresh render"
        );
    }
    assert!(frames[5] != frames[6], "a glyph appears at 3.0");
}

#[test]
fn a_light_leak_warms_from_its_side_and_burns_toward_white() {
    let (w, h) = (320_u32, 180_u32);
    let Some(mut renderer) = renderer(w, h) else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    renderer.upload_video_rgba("grey", 1, 1, &[60, 60, 60, 255]);
    let footage = Layer::Video {
        clip: "c1".into(),
        media: "grey".into(),
        source_time: 0.0,
        transform: Transform {
            scale: w as f32,
            ..Transform::default()
        },
        opacity: 1.0,
        crop: Default::default(),
        frame: None,
        blend: Default::default(),
        stacked: false,
        media_size: [1, 1],
        masks: Vec::new(),
    };
    let leak = |leak: f32| Layer::Adjustment {
        grade: Grade {
            leak,
            leak_x: -1.0,
            ..Grade::default()
        },
        shake: Default::default(),
        glitch: Default::default(),
        blur: Default::default(),
        opacity: 1.0,
    };
    let mut frame = |layers: Vec<Layer>| {
        renderer.render(&Scene {
            width: w,
            height: h,
            layers,
        });
        renderer.read_output().unwrap_or_default()
    };
    let at = |pixels: &[u8], x: u32, y: u32| {
        let i = ((y * w + x) * 4) as usize;
        [pixels[i], pixels[i + 1], pixels[i + 2]]
    };
    let plain = frame(vec![footage.clone()]);
    // Off, it's nothing at all.
    assert_eq!(frame(vec![footage.clone(), leak(0.0)]), plain);
    let soft = frame(vec![footage.clone(), leak(0.6)]);
    save("leak-soft.png", w, h, &soft);
    let [r, g, b] = at(&soft, 20, 70);
    let [far_r, ..] = at(&soft, 300, 70);
    // Warm (red over blue) and strongest on its own side.
    assert!(r > g && g > b, "{r} {g} {b}");
    assert!(r > far_r + 30, "{r} vs {far_r}");
    let burnt = frame(vec![footage, leak(4.0)]);
    save("leak-burnt.png", w, h, &burnt);
    let [r, g, b] = at(&burnt, 20, 70);
    // Strong, its source burns out nearly white.
    assert!(r > 245 && g > 220 && b > 170, "{r} {g} {b}");
}

/// A region's blur drawn only over its box (Nov 3: both passes ran over the
/// whole frame, half of Kroger's render) is the frame the whole-frame blur
/// made: a face's ellipse, a name's box, Kroger's top and bottom bands, and a
/// region half off the frame, over busy detail, within a level or two.
#[test]
#[allow(clippy::unwrap_used)]
fn a_bounded_blur_matches_the_whole_frame_blur() {
    let (w, h) = (1920_u32, 1080_u32);
    let Some(mut renderer) = renderer(w, h) else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let mut frame = vec![0_u8; (w * h * 4) as usize];
    for (i, px) in frame.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (i as u32 % w, i as u32 / w);
        let on = ((x / 7) + (y / 5)) % 2 == 0;
        let lift = if on { 140 } else { 0 };
        *px = [
            (30 + lift + x * 80 / w) as u8,
            (20 + lift + y * 80 / h) as u8,
            (60 + lift) as u8,
            255,
        ];
    }
    renderer.upload_video_rgba("m1", w, h, &frame);
    let footage = Layer::Video {
        clip: "c1".into(),
        media: "m1".into(),
        source_time: 0.0,
        transform: Transform::default(),
        opacity: 1.0,
        crop: Default::default(),
        frame: None,
        blend: Default::default(),
        stacked: false,
        media_size: [1, 1],
        masks: Vec::new(),
    };
    let adjustment = |blur: Blur, opacity: f32| Layer::Adjustment {
        grade: Grade::default(),
        shake: Default::default(),
        glitch: Default::default(),
        blur,
        opacity,
    };
    let region =
        |radius: f32, x: f32, y: f32, width: f32, height: f32, feather: f32, shape: BlurShape| {
            Blur {
                radius,
                x,
                y,
                width,
                height,
                feather,
                shape,
                mosaic: 0.0,
                ..Blur::default()
            }
        };
    let scene = Scene {
        width: w,
        height: h,
        layers: vec![
            footage,
            adjustment(
                region(35.0, -400.0, -100.0, 360.0, 440.0, 24.0, BlurShape::Ellipse),
                1.0,
            ),
            adjustment(
                region(30.0, 450.0, 250.0, 640.0, 160.0, 12.0, BlurShape::Rect),
                1.0,
            ),
            // Kroger's bands.
            adjustment(
                region(9.0, 0.0, -475.2, 1920.0, 151.2, 129.6, BlurShape::Rect),
                1.0,
            ),
            adjustment(
                region(9.0, 0.0, 475.2, 1920.0, 151.2, 129.6, BlurShape::Rect),
                0.7,
            ),
            // Half off the right edge.
            adjustment(
                region(20.0, 900.0, 0.0, 300.0, 300.0, 40.0, BlurShape::Ellipse),
                1.0,
            ),
        ],
    };
    renderer.set_blur_bounds(false);
    renderer.render(&scene);
    let whole = renderer.read_output().unwrap();
    renderer.set_blur_bounds(true);
    renderer.render(&scene);
    let bounded = renderer.read_output().unwrap();
    save("blur-bounded.png", w, h, &bounded);
    let mut worst = 0_u8;
    let mut differing = 0_usize;
    for (a, b) in whole.iter().zip(&bounded) {
        let gap = a.abs_diff(*b);
        worst = worst.max(gap);
        if gap > 0 {
            differing += 1;
        }
    }
    eprintln!("bounded against whole-frame blur: worst {worst} levels, {differing} values differ");
    assert!(
        worst <= 2,
        "a pixel moved by {worst} levels ({differing} values differ)"
    );
}

/// The output's 4:2:0 for an export's encoder (`copy_output_yuv420_to`):
/// BT.709 TV range, chroma filtered as swscale does, the planes tight,
/// matching the RGBA read back to within rounding; pure red is the
/// standard's 63, 102, 240.
#[test]
#[allow(clippy::unwrap_used)]
fn the_output_reads_back_as_bt709_420() {
    let (w, h) = (64u32, 12u32);
    let Some(mut r) = renderer(w, h) else {
        return;
    };
    let mut seed = 7u32;
    let pattern: Vec<u8> = (0..w * h)
        .flat_map(|_| {
            let mut next = || {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                (seed >> 16) as u8
            };
            [next(), next(), next(), 255]
        })
        .collect();
    r.upload_video_rgba("pattern", w, h, &pattern);
    let mut scene = Scene {
        width: w,
        height: h,
        layers: vec![Layer::Video {
            clip: "pattern".into(),
            media: "pattern".into(),
            source_time: 0.0,
            transform: Transform::default(),
            opacity: 1.0,
            crop: Default::default(),
            frame: None,
            blend: BlendMode::Normal,
            stacked: false,
            media_size: [1, 1],
            masks: Vec::new(),
        }],
    };
    let read = |r: &mut Renderer| {
        let buffer = r.yuv420_buffer();
        r.copy_output_yuv420_to(&buffer);
        let slice = buffer.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        r.device()
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        let planes = slice.get_mapped_range().unwrap().to_vec();
        buffer.unmap();
        planes
    };
    assert!(Renderer::yuv420_fits(w, h));
    assert!(!Renderer::yuv420_fits(1350, 1080));
    r.render(&scene);
    let rgba = r.read_output().unwrap();
    let planes = read(&mut r);
    assert_eq!(planes.len(), (w * h * 3 / 2) as usize);
    let (kr, kb) = (0.2126f64, 0.0722f64);
    // BT.709 luma of 0..255 values, 0..1.
    let luma = |rgb: [f64; 3]| (kr * rgb[0] + (1.0 - kr - kb) * rgb[1] + kb * rgb[2]) / 255.0;
    let pixel = |x: u32, y: u32| {
        let p = &rgba[((y * w + x) * 4) as usize..][..3];
        [f64::from(p[0]), f64::from(p[1]), f64::from(p[2])]
    };
    let near = |got: u8, want: f64, what: String| {
        assert!(
            (f64::from(got) - want).abs() <= 0.51,
            "{what}: {got} for {want:.2}"
        );
    };
    for y in 0..h {
        for x in 0..w {
            let want = 16.0 + 219.0 * luma(pixel(x, y));
            near(planes[(y * w + x) as usize], want, format!("Y {x},{y}"));
        }
    }
    // Pairs across averaged, then swscale's bicubic halving down (B 0, C 0.6).
    let taps = [
        -0.0140625, -0.0421875, 0.1203125, 0.4359375, 0.4359375, 0.1203125, -0.0421875, -0.0140625,
    ];
    let (cw, ch) = (w / 2, h / 2);
    for cy in 0..ch {
        for cx in 0..cw {
            let mut rgb = [0.0f64; 3];
            for (tap, weight) in taps.iter().enumerate() {
                let row = (cy as i64 * 2 - 3 + tap as i64).clamp(0, i64::from(h) - 1) as u32;
                let (left, right) = (pixel(cx * 2, row), pixel(cx * 2 + 1, row));
                for c in 0..3 {
                    rgb[c] += weight * (left[c] + right[c]) / 2.0;
                }
            }
            let l = luma(rgb);
            let cb = 128.0 + 224.0 * (rgb[2] / 255.0 - l) / (2.0 * (1.0 - kb));
            let cr = 128.0 + 224.0 * (rgb[0] / 255.0 - l) / (2.0 * (1.0 - kr));
            let at = (cy * cw + cx) as usize;
            near(planes[(w * h) as usize + at], cb, format!("U {cx},{cy}"));
            near(
                planes[(w * h + cw * ch) as usize + at],
                cr,
                format!("V {cx},{cy}"),
            );
        }
    }
    scene.layers = vec![Layer::Solid {
        color: Rgba([1.0, 0.0, 0.0, 1.0]),
        opacity: 1.0,
        gradient: None,
    }];
    r.render(&scene);
    let planes = read(&mut r);
    let (luma_bytes, chroma) = ((w * h) as usize, (cw * ch) as usize);
    assert!(planes[..luma_bytes].iter().all(|&y| y == 63));
    assert!(planes[luma_bytes..][..chroma].iter().all(|&u| u == 102));
    assert!(planes[luma_bytes + chroma..].iter().all(|&v| v == 240));
}

/// Check the decoder's chroma placement and byte conversion against the
/// floating-point BT.709 equations, including the last row and column.
#[test]
#[allow(clippy::unwrap_used)]
fn a_420_upload_matches_the_decoders_rgba() {
    let (w, h) = (64u32, 6u32);
    let Some(mut r) = renderer(w, h) else {
        return;
    };
    let (luma, chroma) = ((w * h) as usize, (w / 2 * h / 2) as usize);
    let mut seed = 11u32;
    let mut planes: Vec<u8> = (0..luma + 2 * chroma)
        .map(|_| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (seed >> 16) as u8
        })
        .collect();
    // Within TV range, as a decoder gives it.
    for (index, value) in planes.iter_mut().enumerate() {
        let (low, high) = if index < luma { (16, 235) } else { (16, 240) };
        *value = (*value).clamp(low, high);
    }
    let scene = Scene {
        width: w,
        height: h,
        layers: vec![Layer::Video {
            clip: "planes".into(),
            media: "planes".into(),
            source_time: 0.0,
            transform: Transform::default(),
            opacity: 1.0,
            crop: Default::default(),
            frame: None,
            blend: BlendMode::Normal,
            stacked: false,
            media_size: [1, 1],
            masks: Vec::new(),
        }],
    };
    r.upload_video_yuv420("planes", w, h, &planes);
    r.render(&scene);
    let rgba = r.read_output().unwrap();
    let (kr, kb) = (0.2126f64, 0.0722f64);
    let core_video = cfg!(target_os = "macos");
    for y in 0..h {
        for x in 0..w {
            let sample = |offset: usize| {
                let at = |dx: u32, dy: u32| {
                    let col = ((x + dx) / 2).min(w / 2 - 1);
                    let row = ((y + dy) / 2).min(h / 2 - 1);
                    f64::from(planes[offset + (row * (w / 2) + col) as usize])
                };
                if core_video {
                    let mean = (at(0, 0) + at(1, 0) + at(0, 1) + at(1, 1)) / 4.0;
                    (mean.floor() - 128.125) * (255.0 / 256.0) / 224.0
                } else {
                    (at(0, 0) - 128.0) / 224.0
                }
            };
            let luma_value = (f64::from(planes[(y * w + x) as usize]) - 16.0) / 219.0;
            let cb = sample(luma);
            let cr = sample(luma + chroma);
            let red = luma_value + 2.0 * (1.0 - kr) * cr;
            let blue = luma_value + 2.0 * (1.0 - kb) * cb;
            let green = (luma_value - kr * red - kb * blue) / (1.0 - kr - kb);
            let got = &rgba[((y * w + x) * 4) as usize..][..4];
            for (channel, want) in [red, green, blue].into_iter().enumerate() {
                let bias = if core_video { 0.5 } else { 0.001 };
                let want = (want.clamp(0.0, 1.0) * 255.0 + bias).floor();
                assert!(
                    (f64::from(got[channel]) - want).abs() <= 1.0,
                    "{x},{y} channel {channel}: {} for {want}",
                    got[channel]
                );
            }
            assert_eq!(got[3], 255);
        }
    }
    let red: Vec<u8> = [vec![63; luma], vec![102; chroma], vec![240; chroma]].concat();
    r.upload_video_yuv420("planes", w, h, &red);
    r.render(&scene);
    let rgba = r.read_output().unwrap();
    for pixel in rgba.chunks(4) {
        assert!(
            pixel[0] >= 253 && pixel[1] <= 2 && pixel[2] <= 2,
            "{pixel:?}"
        );
    }
}

#[test]
#[allow(clippy::unwrap_used)]
fn a_stacked_video_draws_its_picture_over_what_is_beneath_by_its_alpha() {
    let Some(mut r) = renderer(32, 32) else {
        return;
    };
    // A 32×32 picture over its alpha (a 32×64 file): the left half solid
    // red, the right half see-through, a stripe across the middle half seen.
    let file: Vec<u8> = (0..64)
        .flat_map(|y| {
            (0..32).flat_map(move |x| {
                let alpha: u8 = if x < 16 {
                    255
                } else if (12..20).contains(&(y % 32)) {
                    128
                } else {
                    0
                };
                if y < 32 {
                    // Premultiplied red.
                    [alpha, 0, 0, 255]
                } else {
                    [alpha, alpha, alpha, 255]
                }
            })
        })
        .collect();
    r.upload_video_rgba("fx", 32, 64, &file);
    let scene = Scene {
        width: 32,
        height: 32,
        layers: vec![
            Layer::Solid {
                color: Rgba([0.0, 0.0, 1.0, 1.0]),
                opacity: 1.0,
                gradient: None,
            },
            Layer::Video {
                clip: "fx".into(),
                media: "fx".into(),
                source_time: 0.0,
                transform: Transform::default(),
                opacity: 1.0,
                crop: Default::default(),
                frame: None,
                blend: BlendMode::Normal,
                stacked: true,
                media_size: [1, 1],
                masks: Vec::new(),
            },
        ],
    };
    r.render(&scene);
    let pixels = r.read_output().unwrap();
    let at = |x: usize, y: usize| pixels[(y * 32 + x) * 4..][..4].to_vec();
    // Opaque: the picture, filling the frame (its own half, not the file's).
    assert!(
        at(4, 2)[0] > 250 && at(4, 2)[2] < 3,
        "opaque {:?}",
        at(4, 2)
    );
    assert!(
        at(4, 30)[0] > 250 && at(4, 30)[2] < 3,
        "opaque bottom {:?}",
        at(4, 30)
    );
    // See-through: what's beneath.
    assert!(
        at(28, 2)[0] < 3 && at(28, 2)[2] > 250,
        "clear {:?}",
        at(28, 2)
    );
    assert!(
        at(28, 30)[0] < 3 && at(28, 30)[2] > 250,
        "clear bottom {:?}",
        at(28, 30)
    );
    // Half: both, evenly.
    let half = at(28, 16);
    assert!(
        (i32::from(half[0]) - 128).abs() < 8 && (i32::from(half[2]) - 128).abs() < 8,
        "half {half:?}"
    );
}

/// Switching the type of an existing waveform can change the number and order
/// of its blurred layers. A previous layer must never show through.
#[test]
fn a_waveform_switches_between_glowing_bars_and_a_soft_line() {
    let Some(mut r) = renderer(320, 180) else {
        return;
    };
    r.set_peaks("music", (0..=255).cycle().take(1000).collect());
    let mut render = |kind, enabled| {
        r.render(&Scene {
            width: 320,
            height: 180,
            layers: vec![Layer::Waveform {
                clip: "one".into(),
                sources: vec![WaveSource {
                    media: "music".into(),
                    time: 1.5,
                    speed: 1.0,
                    gain: 1.0,
                    from: 0.0,
                    to: 3.0,
                }],
                seconds: 1.5,
                style: WaveformStyle {
                    kind,
                    width: 280.0,
                    height: 86.0,
                    bars: 32,
                    glow: Glow {
                        enabled,
                        radius: 12.,
                        strength: 0.85,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                transform: Transform::default(),
                opacity: 1.0,
            }],
        });
        r.read_output().unwrap()
    };
    let bars = render(WaveformKind::Bars, true);
    let line = render(WaveformKind::Line, false);
    assert!(bars != line);
    assert!(bars != render(WaveformKind::Bars, false));
    assert!(line != render(WaveformKind::Line, true));
    assert!(bars == render(WaveformKind::Bars, true));
    assert!(line == render(WaveformKind::Line, false));
}

#[test]
#[allow(clippy::unwrap_used)]
fn switching_export_fills_keeps_the_picture_and_replaces_the_border() {
    use edit_render::frame::{Fill, Framing};
    let Some(mut renderer) = renderer(160, 90) else {
        return;
    };
    let scene = Scene {
        width: 160,
        height: 90,
        layers: vec![Layer::Solid {
            color: Rgba([0.9, 0.2, 0.1, 1.0]),
            opacity: 1.0,
            gradient: None,
        }],
    };
    for fill in [
        Fill::Stretch,
        Fill::Black,
        Fill::Crop,
        Fill::Blur,
        Fill::Black,
    ] {
        renderer.set_framing(Some(Framing {
            width: 90,
            height: 160,
            fill,
        }));
        renderer.render(&scene);
        let pixels = renderer.read_output().unwrap();
        assert_eq!(pixels.len(), 90 * 160 * 4);
        let center = (80 * 90 + 45) * 4;
        assert!(pixels[center] > 180, "{fill:?}");
        assert_eq!(pixels[0] < 5, fill == Fill::Black, "{fill:?}");
        assert_eq!(pixels[3], 255, "{fill:?}");
    }
    renderer.set_framing(None);
    renderer.render(&scene);
    let pixels = renderer.read_output().unwrap();
    assert_eq!(renderer.picture_size(), (160, 90));
    assert!(pixels[0] > 180);
}
