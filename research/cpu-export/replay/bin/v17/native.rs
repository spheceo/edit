mod letter;
mod title_box;
// Experimental local export planner for evaluated Edit layers. No network or cloud credentials.
use edit_core::{Blur, Layer, MediaKind, Project};
use edit_engine::{mix, render};
use flate2::{write::ZlibEncoder, Compression};
use std::env;
use std::{
    collections::HashMap,
    fs,
    fs::File,
    io::{BufWriter, Write},
    path::Path,
    sync::atomic::AtomicBool,
    time::Instant,
};
type Buf = BufWriter<File>;
fn num(w: &mut Buf, v: i32) {
    w.write_all(&v.to_le_bytes()).unwrap()
}
fn val(w: &mut Buf, v: f64) {
    w.write_all(&v.to_le_bytes()).unwrap()
}
fn floats(w: &mut Buf, v: &[f32]) {
    for &x in v {
        assert!(x.is_finite());
        w.write_all(&x.to_le_bytes()).unwrap()
    }
}
fn rect(w: &mut Buf, b: &Blur) {
    if b.is_off() {
        floats(w, &[0.; 7]);
        return;
    }
    assert!(b.style == edit_core::BlurStyle::Gaussian && b.mosaic == 0.);
    floats(
        w,
        &[
            b.x,
            b.y,
            b.width,
            b.height,
            b.radius,
            b.feather,
            if b.shape == edit_core::BlurShape::Rect {
                1.
            } else {
                0.
            },
        ],
    )
}
struct Glyphs {
    r: letter::Type,
    original: Option<edit_render::Renderer>,
    windows: bool,
    count: [usize; 4],
    seen: HashMap<(String, Option<usize>, u32, u32, bool, bool, [u32; 4]), (i32, f32, f32)>,
    file: Buf,
}
impl Glyphs {
    fn new(dir: &Path) -> Self {
        let r = letter::Type::new();
        Self {
            r,
            original: None,
            windows: env::var_os("ED_TITLE_BOX").is_some(),
            count: [0; 4],
            seen: HashMap::new(),
            file: BufWriter::new(File::create(dir.join("glyphs.bin")).unwrap()),
        }
    }
    fn add(
        &mut self,
        layer: &Layer,
        moving: bool,
        absolute: bool,
        empty: bool,
    ) -> Result<(i32, f32, f32), [usize; 2]> {
        let Layer::Text {
            clip,
            shown_glyphs,
            style,
            animation,
            text,
            local_frame,
            transform,
            opacity,
            ..
        } = layer
        else {
            unreachable!()
        };

        // The renderer offsets a leader before starting the glyph animation.
        // Keep animation frames distinct, and freeze only once every glyph is at rest.
        use edit_core::TextPreset as P;
        let reveal = match animation.preset {
            P::None | P::Word | P::Words => 0.,
            P::Typewriter | P::Rise => {
                animation.duration.max(1.) + animation.stagger.max(0.) * text.chars().count() as f32
            }
            _ => panic!("unchecked text preset"),
        };
        let settled = style
            .leader
            .as_ref()
            .map_or(reveal, |l| l.draw + l.fade.max(reveal));
        let tracking = [
            local_frame.min(settled).to_bits(),
            transform.x.to_bits(),
            transform.y.to_bits(),
            transform.rotation.to_bits(),
        ];
        let key = (
            clip.clone(),
            *shown_glyphs,
            transform.scale.to_bits(),
            opacity.to_bits(),
            moving,
            absolute,
            tracking,
        );
        if let Some(id) = self.seen.get(&key) {
            return Ok(*id);
        }

        let (raw, x, y, w, h, sx, sy) = if empty {
            (vec![], 0, 0, 0, 0, 0., 0.)
        } else if absolute {
            let view = if self.windows {
                title_box::window(layer, &self.r.book, &mut self.r.cache)
                    .unwrap_or_else(title_box::Box2::all)
            } else {
                title_box::Box2::all()
            };
            let (width, height) = (view.width, view.height);
            self.count[0] += 1;
            self.count[1] += (width * height < 1920 * 1080) as usize;
            self.count[2] += width * height;
            let r = self.original.get_or_insert_with(|| {
                let mut r = render::new_renderer(width as u32, height as u32).unwrap();
                r.set_see_through(true);
                r
            });
            r.render(&edit_core::Scene {
                width: width as u32,
                height: height as u32,
                layers: vec![view.translate(layer)],
            });
            let px = r.read_output().unwrap();
            assert_eq!(px.len(), width * height * 4);
            let (mut l, mut t, mut u, mut b) = (width, height, 0usize, 0usize);
            for (y, line) in px.chunks_exact(4 * width).enumerate() {
                if let Some(x) = line.chunks_exact(4).position(|c| c[3] != 0) {
                    l = l.min(x);
                    t = t.min(y);
                    b = y + 1;
                    u = u.max(1 + line.chunks_exact(4).rposition(|c| c[3] != 0).unwrap());
                }
            }
            if b == 0 {
                l = 0;
                t = 0;
            }
            l &= !1;
            t &= !1;
            u = (u + 1) & !1;
            b = (b + 1) & !1;
            let mut out = Vec::with_capacity((u - l) * (b - t) * 4);
            for y in t..b {
                out.extend_from_slice(&px[4 * (width * y + l)..4 * (width * y + u)]);
            }
            {
                // Empty sprites always start at the full canvas origin.
                let (x, y) = if b == 0 {
                    (0, 0)
                } else {
                    (view.left + l, view.top + t)
                };
                (out, x, y, u - l, b - t, 0., 0.)
            }
        } else {
            self.count[3] += 1;
            self.r.draw(layer, moving)?
        };
        let mut z = ZlibEncoder::new(Vec::new(), Compression::fast());
        z.write_all(&raw).unwrap();
        let packed = z.finish().unwrap();
        for i in [x, y, w, h, packed.len()] {
            num(&mut self.file, i as i32)
        }
        self.file.write_all(&packed).unwrap();
        let id = (self.seen.len() as i32, sx, sy);
        self.seen.insert(key, id);
        Ok(id)
    }
}
fn picture(p: &Project, start: i64, end: i64, dir: &Path) {
    let t = Instant::now();
    let mut w = BufWriter::new(File::create(dir.join("picture.bin")).unwrap());
    w.write_all(b"EDR5").unwrap();
    num(&mut w, (end - start) as i32);
    num(&mut w, start as i32);
    num(&mut w, p.media.len() as i32);
    let mut idx = HashMap::new();
    for (i, m) in p.media.iter().enumerate() {
        idx.insert(m.id.clone(), (i as i32, m));
        num(
            &mut w,
            match m.kind {
                MediaKind::Video => 1,
                MediaKind::Image => 2,
                MediaKind::Audio => 0,
            },
        );
        num(&mut w, m.width as i32);
        num(&mut w, m.height as i32);
        num(&mut w, m.stacked_alpha as i32);
        val(&mut w, m.fps);
        let (path, patch) = if let Some(orig) = &m.cleaned_from {
            let src = p.media(orig).unwrap();
            assert_eq!((m.width, m.height, m.fps), (src.width, src.height, src.fps));
            assert!(
                m.cleaned_ranges.is_some()
                    && m.id.starts_with('m')
                    && m.id[1..].chars().all(|c| c.is_ascii_digit())
            );
            let edits = dir.join("edits");
            fs::create_dir_all(&edits).unwrap();
            let mut cover =
                BufWriter::new(File::create(edits.join(format!("{}.idx", m.id))).unwrap());
            let step = (m.fps * 10.).round() as usize;
            let total = (m.fps * src.duration).round() as usize;
            for from in (0..total).step_by(step) {
                let to = (from + step).min(total);
                if m.cleaned_ranges
                    .as_ref()
                    .unwrap()
                    .iter()
                    .any(|[a, b]| a - 2.0 < to as f64 / m.fps && b + 2.0 > from as f64 / m.fps)
                {
                    writeln!(cover, "{from}").unwrap();
                }
            }
            (&src.path, m.id.as_str())
        } else {
            (&m.path, "")
        };
        num(&mut w, path.len() as i32);
        w.write_all(path.as_bytes()).unwrap();
        num(&mut w, patch.len() as i32);
        w.write_all(patch.as_bytes()).unwrap();
    }
    let mut glyphs = Glyphs::new(dir);
    let mut shape = [0; 5];
    for k in start..end {
        let scene = edit_core::evaluate_seen(p, k);
        for layer in &scene.layers {
            match layer {
                Layer::Video {
                    media,
                    source_time,
                    transform,
                    opacity,
                    crop,
                    frame,
                    blend,
                    stacked,
                    masks,
                    ..
                } => {
                    let (id, m) = idx[media];
                    assert!(
                        crop.is_none()
                            && frame.as_ref().is_none_or(|b| m.kind == MediaKind::Image
                                && b.width == 0.
                                && b.glow == 0.
                                && b.shadow.is_finite())
                            && blend.is_normal()
                            && *stacked == m.stacked_alpha
                            && transform.rotation == 0.
                    );
                    if *opacity <= 0. {
                        continue;
                    }
                    assert!(transform.scale > 0. && source_time.is_finite());
                    num(&mut w, 1);
                    shape[0] += 1;
                    num(&mut w, id);
                    val(&mut w, *source_time);
                    floats(
                        &mut w,
                        &[transform.x, transform.y, transform.scale, *opacity],
                    );
                    floats(&mut w, &[frame.as_ref().map_or(0., |b| b.shadow)]);
                    num(&mut w, masks.len() as i32);
                    for b in masks {
                        rect(&mut w, &b.blur(m.width, m.height));
                        shape[4] += 1
                    }
                }
                Layer::Text {
                    opacity,
                    transform,
                    style,
                    clip,
                    ..
                } => {
                    if *opacity <= 0. {
                        continue;
                    }
                    num(&mut w, 2);
                    if style.leader.is_some() {
                        // Draw the leader with the stock absolute transform exactly once.
                        let allow = glyphs.windows;
                        // Never move a leader controlled by another clip or track
                        // to a different viewport. Its rasterized edge can flip.
                        glyphs.windows &= p.clip(clip).is_some_and(|c| {
                            c.parent.is_none() && c.keyframes.is_empty() && c.track_lost.is_none()
                        });
                        let (id, _, _) = glyphs.add(layer, false, true, false).unwrap();
                        glyphs.windows = allow;
                        num(&mut w, id);
                        floats(&mut w, &[0., 0., 0.]);
                        shape[1] += 1;
                        continue;
                    }
                    let mut pose = layer.clone();
                    if let Layer::Text { transform, .. } = &mut pose {
                        transform.x = 0.;
                        transform.y = 0.;
                        transform.rotation = 0.;
                    }
                    let moving = transform.rotation != 0.
                        || transform.x.fract() != 0.
                        || transform.y.fract() != 0.;
                    let (id, x, y) = match glyphs.add(&pose, moving, false, false) {
                        Ok(sprite) => sprite,
                        Err([width, height]) => {
                            // Raster space includes the background and the spread
                            // of the shadow and glows. Allow a two-pixel filter margin.
                            let (s, c) = transform.rotation.to_radians().sin_cos();
                            let rx = 0.5 * (c.abs() * width as f32 + s.abs() * height as f32);
                            let ry = 0.5 * (s.abs() * width as f32 + c.abs() * height as f32);
                            let offscreen =
                                transform.x.abs() > 962. + rx || transform.y.abs() > 542. + ry;
                            let (id, _, _) = glyphs.add(layer, false, true, offscreen).unwrap();
                            // This sprite is in screen coordinates already. Its
                            // underlying pose and reveal are part of its cache key.
                            num(&mut w, id);
                            floats(&mut w, &[0., 0., 0.]);
                            shape[1] += 1;
                            eprintln!("viewport text at frame {k} offscreen {offscreen}");
                            continue;
                        }
                    };
                    num(&mut w, id);
                    let (sin, cos) = transform.rotation.to_radians().sin_cos();
                    floats(
                        &mut w,
                        &[
                            transform.x + cos * x - sin * y,
                            transform.y + sin * x + cos * y,
                            transform.rotation,
                        ],
                    );
                    shape[1] += 1
                }
                Layer::Adjustment {
                    grade: g,
                    shake,
                    glitch,
                    blur,
                    opacity,
                } => {
                    assert!(*shake == Default::default() && glitch.amount == 0.);
                    assert!(g.chromatic == 0. && g.sharpen == 0. && g.lens == 0.);
                    if *opacity <= 0. {
                        continue;
                    }
                    num(&mut w, 3);
                    shape[2] += 1;
                    rect(&mut w, blur);
                    floats(
                        &mut w,
                        &[
                            *opacity,
                            g.exposure,
                            g.contrast,
                            g.saturation,
                            g.temperature,
                            g.vignette,
                            g.vignette_x,
                            g.vignette_y,
                            g.vignette_size,
                            g.vignette_aspect,
                            g.focus_exposure,
                            g.vignette_saturation,
                            g.leak,
                            g.leak_x,
                            g.grain,
                            g.scanlines,
                            g.fade,
                            glitch.seed,
                        ],
                    )
                }
                Layer::Solid {
                    color,
                    opacity,
                    gradient,
                } => {
                    num(&mut w, if gradient.is_some() { 6 } else { 4 });
                    shape[3] += 1;
                    floats(&mut w, &color.0);
                    floats(&mut w, &[*opacity]);
                    if let Some(g) = gradient {
                        assert!(g.from != g.to);
                        floats(&mut w, &[g.from, g.to]);
                    }
                }
                _ => panic!("unsupported layer on frame {k}"),
            }
        }
        num(&mut w, 0);
        if (k + 1 - start) % 4500 == 0 {
            eprintln!(
                "planned {} in {:.3}s",
                k + 1 - start,
                t.elapsed().as_secs_f64()
            )
        }
    }
    w.flush().unwrap();
    glyphs.file.flush().unwrap();
    eprintln!("text-counters {:?}", glyphs.count);
    println!(
        "plan frames={} distinct_texts={} layers={shape:?} time={:.3}s",
        end - start,
        glyphs.seen.len(),
        t.elapsed().as_secs_f64()
    );
}
fn audio(p: &Project, start: i64, end: i64, dir: &Path, mode: &str) {
    let t = Instant::now();
    let parts = mix::parts(
        &render::heard_segments(p, start, end),
        |id| {
            let m = p.media(id)?;
            let raw = match m.cleaned_from.as_ref() {
                Some(parent) => p.media(parent)?,
                None => m,
            };
            Some(Path::new(&raw.path).to_owned())
        },
        start as f64 / 30.,
        (end - start) as f64 / 30.,
    );
    assert!(!parts.is_empty());
    let count = (end - start) as usize * 1600;
    let output = dir.join("sound.m4a");
    let never = AtomicBool::new(false);
    if mode == "kept" {
        let opts = mix::Kept {
            bitrate: 320000,
            loudness: Some(-14.),
            audiotoolbox: false,
            background: false,
        };
        mix::render_kept(
            &parts,
            count,
            &opts,
            &output,
            &dir.join("blocks"),
            &never,
            |_| {},
        )
        .unwrap();
    } else {
        let scratch = dir.join("sound.raw");
        let mut codec = vec!["-c:a".into(), "aac".into(), "-b:a".into(), "320000".into()];
        if mode == "fast" {
            codec.extend(["-aac_coder".into(), "fast".into()]);
        }
        mix::render(
            &parts,
            count,
            Some(-14.),
            &mix::Encoding {
                codec: &codec,
                aac: None,
            },
            &output,
            &scratch,
            &never,
            |_| {},
        )
        .unwrap();
        fs::remove_file(scratch).unwrap();
    }
    println!(
        "sound samples={count} clips={} time={:.3}s",
        parts.len(),
        t.elapsed().as_secs_f64()
    );
}
fn main() {
    let args: Vec<_> = env::args().collect();
    let project = Path::new(&args[1]).canonicalize().unwrap();
    let src = project.parent().unwrap();
    let mut p: Project = serde_json::from_slice(&fs::read(&project).unwrap()).unwrap();
    assert!(p.settings.width == 1920 && p.settings.height == 1080 && p.fps() == 30.);
    for m in &mut p.media {
        assert!(m.path.starts_with("unused/") || m.path.starts_with("assets/"));
        let path = src.join(&m.path);
        if path.exists() {
            assert!(path.canonicalize().unwrap().starts_with(src));
        }
        m.path = path.to_str().unwrap().to_string();
    }
    let dir = Path::new(&args[2]);
    fs::create_dir_all(dir).unwrap();
    let start = args[3].parse::<i64>().unwrap();
    let end = args[4].parse::<i64>().unwrap().min(p.duration());
    assert!(end > start && start >= 0);
    match args[5].as_str() {
        "picture" => picture(&p, start, end, dir),
        arg @ ("sound" | "kept" | "fast") => audio(&p, start, end, dir, arg),
        _ => panic!("mode"),
    }
}
