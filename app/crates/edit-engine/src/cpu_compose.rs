//! Compose common export scenes directly in limited-range BT.709 planes.
//! Unchanged footage can bypass rendering on any machine. On software
//! adapters we also handle video, graphics, text, privacy blurs and grades
//! here. Check the entire scene up front so an unsupported layer sends
//! that frame to the shared renderer with every effect intact.

use std::collections::HashMap;
use std::sync::OnceLock;

use edit_core::{BlendMode, Grade, Layer, Rgba, Scene, Transform};
use edit_render::Renderer;

use crate::render::Order;

#[cfg(target_arch = "x86_64")]
mod avx2;
mod blur;
mod grade;
mod horizontal;
mod text;
mod video;

use text::{blend_sprite, text_cache_key};
use video::{blend_stacked_video, blend_video};

/// A decoded source frame retained in CPU memory for direct compositing.
pub(crate) struct CpuFrame {
    pub width: u32,
    pub height: u32,
    pub order: Order,
    pub pixels: Vec<u8>,
}

impl CpuFrame {
    pub(crate) fn native_planes(&self, width: u32, height: u32) -> Option<&[u8]> {
        if self.order != Order::Yuv420 || (self.width, self.height) != (width, height) {
            return None;
        }
        self.pixels.get(..width as usize * height as usize * 3 / 2)
    }
}

/// Precomputed BT.709 + sRGB/linear lookup tables (initialized once per process).
struct Tables {
    srgb_to_lin: [f32; 256],
    /// Fixed-point Q10 YUV709 -> 8-bit sRGB tables: `(y_q10[y] + cr_r_q10[cr] + 512) >> 10` in `0..=255`.
    y_q10: [i32; 256],
    cr_r_q10: [i32; 256],
    cb_b_q10: [i32; 256],
    cb_g_q10: [i32; 256],
    cr_g_q10: [i32; 256],
    /// TV-range stacked-alpha `ya` (16..=235) -> `0..=256` blend weight.
    alpha_219: [i32; 256],
}

fn tables() -> &'static Tables {
    static TABLES: OnceLock<Tables> = OnceLock::new();
    TABLES.get_or_init(|| {
        const KR: f32 = 0.2126;
        const KB: f32 = 0.0722;
        const KG: f32 = 1.0 - KR - KB;
        let mut srgb_to_lin = [0.0; 256];
        let mut y_q10 = [0i32; 256];
        let mut cr_r_q10 = [0i32; 256];
        let mut cb_b_q10 = [0i32; 256];
        let mut cb_g_q10 = [0i32; 256];
        let mut cr_g_q10 = [0i32; 256];
        let mut alpha_219 = [0i32; 256];
        for i in 0..256 {
            let v = i as f32;
            let yf = (v - 16.0) / 219.0;
            let c = (v - 128.0) / 224.0;
            let dr = 2.0 * (1.0 - KR) * c;
            let db = 2.0 * (1.0 - KB) * c;
            let scale = 255.0 * 1024.0;
            if let Some(slot) = y_q10.get_mut(i) {
                *slot = (yf * scale).round() as i32;
            }
            if let Some(slot) = cr_r_q10.get_mut(i) {
                *slot = (dr * scale).round() as i32;
            }
            if let Some(slot) = cb_b_q10.get_mut(i) {
                *slot = (db * scale).round() as i32;
            }
            if let Some(slot) = cr_g_q10.get_mut(i) {
                *slot = (-KR * dr / KG * scale).round() as i32;
            }
            if let Some(slot) = cb_g_q10.get_mut(i) {
                *slot = (-KB * db / KG * scale).round() as i32;
            }
            if let Some(slot) = alpha_219.get_mut(i) {
                *slot = ((i as i32 - 16).clamp(0, 219) * 256 + 109) / 219;
            }
            let s = v / 255.0;
            let lin = if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            };
            if let Some(slot) = srgb_to_lin.get_mut(i) {
                *slot = lin;
            }
        }
        Tables {
            srgb_to_lin,
            y_q10,
            cr_r_q10,
            cb_b_q10,
            cb_g_q10,
            cr_g_q10,
            alpha_219,
        }
    })
}

/// Safe zero-bounds-check lookup into a 256-entry LUT indexed by `u8`.
#[inline(always)]
#[allow(clippy::indexing_slicing)]
fn lut256<T: Copy>(lut: &[T; 256], index: u8) -> T {
    lut[usize::from(index)]
}

#[inline]
fn lin_to_srgb_exact(c: f32) -> f32 {
    if c <= 0.0 {
        0.0
    } else if c <= 0.0031308 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// BT.709 TV-range Y, U, V from 8-bit sRGB `[r, g, b]`.
#[inline]
fn rgb_to_yuv709(r: i32, g: i32, b: i32) -> (u8, u8, u8) {
    let (y, u, v) = premult_rgb_to_yuv_off(r, g, b);
    ((y + 16) as u8, (u + 128) as u8, (v + 128) as u8)
}

// Q16 coefficients shared with the packed RGB conversion.
const Y_709: [i32; 3] = [11966, 40255, 4064];
const U_709: [i32; 3] = [-6596, -22191, 28787];
const V_709: [i32; 3] = [28787, -26149, -2638];

/// BT.709 TV-range offsets (Y-16, U-128, V-128) from 8-bit premultiplied RGB.
#[inline]
fn premult_rgb_to_yuv_off(r: i32, g: i32, b: i32) -> (i16, i16, i16) {
    let component = |[kr, kg, kb]: [i32; 3]| ((kr * r + kg * g + kb * b + 32768) >> 16) as i16;
    (component(Y_709), component(U_709), component(V_709))
}

#[cfg(test)]
#[inline]
fn yuv709_len(w: u32, h: u32) -> usize {
    let y = w as usize * h as usize;
    let uv = (w as usize / 2) * (h as usize / 2);
    y + 2 * uv
}

#[inline]
fn is_identity_transform(t: &Transform) -> bool {
    t.x.abs() < 1e-4 && t.y.abs() < 1e-4 && (t.scale - 1.0).abs() < 1e-4 && t.rotation.abs() < 1e-4
}

/// The one unchanged layer that may go directly to the encoder if its
/// decoded format and dimensions also match the output.
pub(crate) fn passthrough_clip(scene: &Scene) -> Option<&str> {
    let [layer] = scene.layers.as_slice() else {
        return None;
    };
    unchanged_video(layer)
}

fn unchanged_video(layer: &Layer) -> Option<&str> {
    let Layer::Video {
        clip,
        transform,
        opacity,
        crop,
        frame,
        blend,
        stacked,
        masks,
        ..
    } = layer
    else {
        return None;
    };
    if (*opacity - 1.0).abs() < 1e-4
        && is_identity_transform(transform)
        && crop.is_none()
        && frame.is_none()
        && *blend == BlendMode::Normal
        && !*stacked
        && masks.is_empty()
    {
        Some(clip.as_str())
    } else {
        None
    }
}

fn grade_supported(g: &Grade) -> bool {
    g.chromatic == 0.0
        && g.sharpen == 0.0
        && g.lens == 0.0
        && g.leak == 0.0
        && g.scanlines == 0.0
        && g.grain == 0.0
}

fn grade_active(g: &Grade) -> bool {
    g.exposure != 0.0
        || g.contrast != 0.0
        || g.saturation != 0.0
        || g.temperature != 0.0
        || g.vignette != 0.0
        || g.focus_exposure != 0.0
        || g.vignette_saturation != 0.0
        || g.fade != 0.0
}

/// Why `CpuCompositor` cannot handle `scene`, or `None` when it can render every layer natively.
pub(crate) fn fallback_reason(
    scene: &Scene,
    clips: &HashMap<String, CpuFrame>,
    width: u32,
    height: u32,
    framed: bool,
) -> Option<&'static str> {
    if framed || width < 2 || height < 2 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return Some("framed_or_size");
    }
    for layer in &scene.layers {
        match layer {
            Layer::Solid { gradient, .. } => {
                if gradient.is_some_and(|ramp| ramp.from == ramp.to) {
                    return Some("solid_gradient");
                }
            }
            Layer::Video {
                clip,
                transform,
                opacity,
                frame,
                blend,
                stacked,
                media_size,
                masks,
                ..
            } => {
                if *opacity <= 0.0 {
                    continue;
                }
                if transform.rotation.abs() >= 1e-4 {
                    return Some("video_rotation");
                }
                if transform.scale <= 0.0 {
                    return Some("video_scale");
                }
                if frame.is_some() {
                    return Some("video_frame");
                }
                if *blend != BlendMode::Normal {
                    return Some("video_blend");
                }
                let Some(src) = clips.get(clip) else {
                    return Some("video_missing_clip");
                };
                if src.width < 2 || src.height < 2 {
                    return Some("video_tiny");
                }
                // Source pixels and mask coordinates must agree exactly.
                // Keep privacy masks and special fills on the shared renderer.
                if !masks.is_empty()
                    && (*stacked
                        || src.native_planes(media_size[0], media_size[1]).is_none()
                        || !masks.iter().all(blur::can_mask))
                {
                    return Some("video_masks");
                }
            }
            Layer::Text { opacity, .. } => {
                if *opacity <= 0.0 {
                    continue;
                }
            }
            Layer::Adjustment {
                grade,
                shake,
                glitch,
                blur,
                opacity,
            } => {
                if *opacity <= 0.0 {
                    continue;
                }
                let shake_active = shake.x != 0.0
                    || shake.y != 0.0
                    || shake.rotation != 0.0
                    || shake.from_x != 0.0
                    || shake.from_y != 0.0
                    || shake.from_rotation != 0.0
                    || (shake.zoom - 1.0).abs() > 1e-4;
                if shake_active {
                    return Some("adj_shake");
                }
                if glitch.amount != 0.0 {
                    return Some("adj_glitch");
                }
                if !grade_supported(grade) {
                    return Some("adj_grade_fx");
                }
                // Pixelated masks need the preview's prefilter. A single
                // unfiltered sample from each block can expose source detail.
                if blur.mosaic > 0.0 {
                    return Some("adj_mosaic");
                }
                if !blur.is_off()
                    && !blur::fits(
                        blur.is_whole_frame(),
                        edit_render::BlurKernel::new(blur, height as f32).sigma,
                    )
                {
                    return Some("adj_blur_radius");
                }
            }
            Layer::Waveform { .. } => return Some("waveform"),
        }
    }
    None
}

/// Tightly cropped, premultiplied BT.709 sprite cached for a text layer.
#[derive(Default)]
struct TextSprite {
    x0: usize,
    y0: usize,
    w: usize,
    h: usize,
    /// Premultiplied Y-16 offset per pixel (`w * h`).
    y_off: Vec<i16>,
    /// Alpha per pixel `0..=255` (`w * h`).
    alpha: Vec<u8>,
    /// Premultiplied U-128 offset per 2x2 chroma cell (`(w/2) * (h/2)`).
    u_off: Vec<i16>,
    /// Premultiplied V-128 offset per 2x2 chroma cell (`(w/2) * (h/2)`).
    v_off: Vec<i16>,
    /// Average alpha per 2x2 chroma cell `0..=255`.
    uv_alpha: Vec<u8>,
    last_used: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct VignetteKey {
    w: u32,
    h: u32,
    at_x: u32,
    at_y: u32,
    size: u32,
    aspect: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct GradeCurveKey {
    exposure: u32,
    temperature: u32,
    contrast: u32,
    focus_exposure: u32,
    fade: u32,
    opacity: u32,
    folded: bool,
}

/// Cached per-channel Q12 transfer curves (sRGB->linear->exposure*temp->sRGB->contrast,
/// optionally folding fade+opacity when saturation==0 and no vignette is active).
struct GradeCurves {
    key: GradeCurveKey,
    /// `[bucket][channel 0..3][input 0..256]` in Q12 (`0..=4096` for 0.0..=1.0).
    /// When `focus_exposure == 0`, only bucket 0 is populated; otherwise 32 falloff buckets.
    luts: Vec<[[i32; 256]; 3]>,
}

/// Per-lane CPU compositor timing breakdown for diagnostics.
#[derive(Default)]
pub(crate) struct CpuStats {
    pub video_ns: u64,
    pub stacked_ns: u64,
    pub text_blend_ns: u64,
    pub text_raster_ns: u64,
    pub text_hits: u64,
    pub text_misses: u64,
    pub blur_ns: u64,
    pub grade_ns: u64,
}

impl CpuStats {
    pub(crate) fn summary(&self) -> String {
        let ms = |ns: u64| ns as f64 / 1e6;
        format!(
            "video={:.0}ms stacked={:.0}ms text_blend={:.0}ms text_raster={:.0}ms (hits={} misses={}) blur={:.0}ms grade={:.0}ms",
            ms(self.video_ns),
            ms(self.stacked_ns),
            ms(self.text_blend_ns),
            ms(self.text_raster_ns),
            self.text_hits,
            self.text_misses,
            ms(self.blur_ns),
            ms(self.grade_ns),
        )
    }
}

/// Stateful CPU compositor owned by one export lane.
pub(crate) struct CpuCompositor {
    width: u32,
    height: u32,
    text_renderer: Option<Renderer>,
    sprites: HashMap<u64, TextSprite>,
    clock: u64,
    vignette_key: Option<VignetteKey>,
    /// Precomputed vignette falloff in Q12 (`0..=4096`).
    vignette_falloff: Vec<u16>,
    grade_curves: Option<GradeCurves>,
    scaling: video::Scaling,
    blur: blur::Scratch,
    pub(crate) stats: CpuStats,
}

impl CpuCompositor {
    pub(crate) fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            text_renderer: None,
            sprites: HashMap::new(),
            clock: 0,
            vignette_key: None,
            vignette_falloff: Vec::new(),
            grade_curves: None,
            scaling: video::Scaling::default(),
            blur: blur::Scratch::default(),
            stats: CpuStats::default(),
        }
    }

    /// Composes `scene` into `out` as tightly packed BT.709 TV-range YUV420p.
    pub(crate) fn compose(
        &mut self,
        scene: &Scene,
        clips: &HashMap<String, CpuFrame>,
        out: &mut Vec<u8>,
    ) -> Result<(), String> {
        let w = self.width as usize;
        let h = self.height as usize;
        let y_len = w * h;
        let uv_len = (w / 2) * (h / 2);
        let total = y_len + 2 * uv_len;
        // A fullscreen base can seed the planes directly, even when more
        // layers above it prevent handing the picture to the encoder as-is.
        let base = scene
            .layers
            .first()
            .and_then(unchanged_video)
            .and_then(|clip| clips.get(clip))
            .and_then(|src| src.native_planes(self.width, self.height));
        out.clear();
        if let Some(planes) = base {
            out.extend_from_slice(planes);
        } else {
            out.resize(y_len, 16);
            out.resize(total, 128);
        }

        for layer in scene.layers.iter().skip(usize::from(base.is_some())) {
            match layer {
                Layer::Solid {
                    color,
                    opacity,
                    gradient,
                } => {
                    blend_solid(out, w, h, *color, *opacity, *gradient);
                }
                Layer::Video {
                    clip,
                    transform,
                    opacity,
                    crop,
                    stacked,
                    masks,
                    ..
                } => {
                    if *opacity <= 0.0 {
                        continue;
                    }
                    let Some(src) = clips.get(clip) else {
                        return Err(format!("cpu compositor missing decoded clip {clip}"));
                    };
                    let src = if masks.is_empty() {
                        src
                    } else {
                        let t0 = std::time::Instant::now();
                        let picture = self.blur.masked(src, masks);
                        self.stats.blur_ns += t0.elapsed().as_nanos() as u64;
                        picture
                    };
                    if *stacked {
                        let t0 = std::time::Instant::now();
                        blend_stacked_video(out, w, h, src, transform, *opacity, crop);
                        self.stats.stacked_ns += t0.elapsed().as_nanos() as u64;
                    } else {
                        let t0 = std::time::Instant::now();
                        blend_video(
                            out,
                            (w, h),
                            src,
                            transform,
                            *opacity,
                            crop,
                            &mut self.scaling,
                        );
                        self.stats.video_ns += t0.elapsed().as_nanos() as u64;
                    }
                }
                Layer::Text { opacity, .. } => {
                    if *opacity <= 0.0 {
                        continue;
                    }
                    self.clock += 1;
                    let key = text_cache_key(layer);
                    if let Some(sprite) = self.sprites.get_mut(&key) {
                        sprite.last_used = self.clock;
                        let t0 = std::time::Instant::now();
                        blend_sprite(out, w, h, sprite);
                        self.stats.text_blend_ns += t0.elapsed().as_nanos() as u64;
                        self.stats.text_hits += 1;
                    } else {
                        let t0 = std::time::Instant::now();
                        let sprite = self.rasterize_text(layer)?;
                        self.stats.text_raster_ns += t0.elapsed().as_nanos() as u64;
                        let t1 = std::time::Instant::now();
                        blend_sprite(out, w, h, &sprite);
                        self.stats.text_blend_ns += t1.elapsed().as_nanos() as u64;
                        self.stats.text_misses += 1;
                        self.insert_sprite(key, sprite);
                    }
                }
                Layer::Adjustment {
                    grade,
                    blur,
                    opacity,
                    ..
                } => {
                    if *opacity <= 0.0 {
                        continue;
                    }
                    if !blur.is_off() {
                        let t0 = std::time::Instant::now();
                        self.blur
                            .apply(out, [self.width, self.height], blur, *opacity);
                        self.stats.blur_ns += t0.elapsed().as_nanos() as u64;
                    }
                    if grade_active(grade) {
                        let t0 = std::time::Instant::now();
                        self.apply_grade(out, grade, *opacity);
                        self.stats.grade_ns += t0.elapsed().as_nanos() as u64;
                    }
                }
                Layer::Waveform { .. } => {
                    return Err("waveform layer requires GPU fallback".to_owned());
                }
            }
        }
        Ok(())
    }
}

/// A solid's opacity is constant down the canvas. Match layer.wgsl at
/// each column's centre and share the two columns' coverage for chroma.
fn blend_solid(
    out: &mut [u8],
    w: usize,
    h: usize,
    color: Rgba,
    opacity: f32,
    gradient: Option<edit_core::Gradient>,
) {
    let Rgba([cr, cg, cb, ca]) = color;
    let a = (ca * opacity).clamp(0.0, 1.0);
    if a <= 0.0 {
        return;
    }
    let (fy, fu, fv) = rgb_to_yuv709(
        (cr.clamp(0.0, 1.0) * 255.0).round() as i32,
        (cg.clamp(0.0, 1.0) * 255.0).round() as i32,
        (cb.clamp(0.0, 1.0) * 255.0).round() as i32,
    );
    let (y, uv) = out.split_at_mut(w * h);
    let (u, v) = uv.split_at_mut(w * h / 4);
    let mix = |pixel: &mut u8, color: u8, weight: u16| {
        *pixel =
            ((u16::from(*pixel) * (256 - weight) + u16::from(color) * weight + 128) >> 8) as u8;
    };
    let Some(ramp) = gradient else {
        let weight = (a * 256.0).round() as u16;
        for (plane, color) in [(y, fy), (u, fu), (v, fv)] {
            if weight == 256 {
                plane.fill(color);
            } else {
                for pixel in plane {
                    mix(pixel, color, weight);
                }
            }
        }
        return;
    };
    let luma: Vec<_> = (0..w)
        .map(|x| {
            let t = ((x as f32 + 0.5) / w as f32 - ramp.from) / (ramp.to - ramp.from);
            (smoothstep(0., 1., t) * a * 256.).round() as u16
        })
        .collect();
    let chroma: Vec<_> = luma
        .as_chunks::<2>()
        .0
        .iter()
        .map(|[a, b]| (a + b).div_ceil(2))
        .collect();
    for (plane, color, weights) in [(y, fy, &luma), (u, fu, &chroma), (v, fv, &chroma)] {
        for row in plane.chunks_exact_mut(weights.len()) {
            for (dst, &weight) in row.iter_mut().zip(weights) {
                mix(dst, color, weight);
            }
        }
    }
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0).max(1e-6)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
mod tests;
