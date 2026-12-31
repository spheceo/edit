//! Native CPU BT.709 YUV420 compositor for export frames.
//!
//! Avoids Mesa lavapipe (software Vulkan) overhead on CPU-only Linux machines and
//! provides zero-copy YUV420 passthrough for unmodified full-frame video on all
//! machines (GPU and CPU alike).
//!
//! Every frame is checked before compositing: standard video, stills, stacked-alpha
//! graphics, cached text/captions, Gaussian/mosaic privacy blurs, and color grading
//! compose directly into BT.709 TV-range 4:2:0 planes. Any frame containing an
//! advanced shader effect (shake, glitch, chromatic aberration, sharpen, lens,
//! light leak, grain, scanlines, smooth-fill blur, rotation, border/shadow, masks,
//! gradients, waveforms, or non-normal blend modes) falls back transparently to
//! `edit-render` (wgpu) for that exact frame. Zero features are removed.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::OnceLock;

use edit_core::{
    BlendMode, Blur, BlurShape, BlurStyle, Crop, Grade, Layer, Rgba, Scene, TextPreset, Transform,
};
use edit_render::Renderer;

use crate::render::Order;

/// A decoded source frame retained in CPU memory for direct compositing.
pub(crate) struct CpuFrame {
    pub width: u32,
    pub height: u32,
    pub order: Order,
    pub pixels: Vec<u8>,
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
    let y = 16 + ((11966 * r + 40255 * g + 4064 * b + 32768) >> 16);
    let u = 128 + ((-6596 * r - 22191 * g + 28787 * b + 32768) >> 16);
    let v = 128 + ((28787 * r - 26149 * g - 2638 * b + 32768) >> 16);
    (
        y.clamp(0, 255) as u8,
        u.clamp(0, 255) as u8,
        v.clamp(0, 255) as u8,
    )
}

/// BT.709 TV-range Y, U, V offsets (premultiplied: Y-16, U-128, V-128) from 8-bit premultiplied RGB.
#[inline]
fn premult_rgb_to_yuv_off(r: i32, g: i32, b: i32) -> (i16, i16, i16) {
    let y = (11966 * r + 40255 * g + 4064 * b + 32768) >> 16;
    let u = (-6596 * r - 22191 * g + 28787 * b + 32768) >> 16;
    let v = (28787 * r - 26149 * g - 2638 * b + 32768) >> 16;
    (y as i16, u as i16, v as i16)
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

/// True when `scene` is strictly a single unmodified full-frame opaque video layer
/// whose decoded bytes can bypass compositing completely (zero-copy passthrough).
pub(crate) fn passthrough_clip(
    scene: &Scene,
    width: u32,
    height: u32,
    framed: bool,
) -> Option<&str> {
    if framed || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return None;
    }
    let [layer] = scene.layers.as_slice() else {
        return None;
    };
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
                if gradient.is_some() {
                    return Some("solid_gradient");
                }
            }
            Layer::Video {
                clip,
                transform,
                opacity,
                frame,
                blend,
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
                if !masks.is_empty() {
                    return Some("video_masks");
                }
                let Some(src) = clips.get(clip) else {
                    return Some("video_missing_clip");
                };
                if src.width < 2 || src.height < 2 {
                    return Some("video_tiny");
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
                if !blur.is_off() && !matches!(blur.style, BlurStyle::Gaussian | BlurStyle::Smooth)
                {
                    return Some("adj_blur_style");
                }
            }
            Layer::Waveform { .. } => return Some("waveform"),
        }
    }
    None
}

/// Whether `CpuCompositor` can render every layer in `scene` with exact visual parity.
#[cfg(test)]
pub(crate) fn can_compose(
    scene: &Scene,
    clips: &HashMap<String, CpuFrame>,
    width: u32,
    height: u32,
    framed: bool,
) -> bool {
    fallback_reason(scene, clips, width, height, framed).is_none()
}

/// Tightly cropped premultiplied BT.709 sprite cached for a text/caption layer.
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
    scale_row: Vec<u8>,
    scale_rgba_row0: Vec<u8>,
    scale_rgba_row1: Vec<u8>,
    scale_x_taps: Vec<(u16, u16)>,
    blur_tmp_a: Vec<f32>,
    blur_tmp_b: Vec<f32>,
    blur_src: Vec<u8>,
    pub(crate) stats: CpuStats,
}

const MAX_SPRITES: usize = 64;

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
            scale_row: Vec::new(),
            scale_rgba_row0: Vec::new(),
            scale_rgba_row1: Vec::new(),
            scale_x_taps: Vec::new(),
            blur_tmp_a: Vec::new(),
            blur_tmp_b: Vec::new(),
            blur_src: Vec::new(),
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
        out.resize(total, 0);

        // Skip clearing to black when layer 0 overwrites the entire canvas opaquely.
        let mut cleared = false;
        if let Some(Layer::Video {
            clip,
            transform,
            opacity,
            crop,
            stacked,
            ..
        }) = scene.layers.first()
        {
            if !*stacked
                && (*opacity - 1.0).abs() < 1e-4
                && is_identity_transform(transform)
                && crop.is_none()
            {
                if let Some(src) = clips.get(clip) {
                    if src.order == Order::Yuv420
                        && src.width == self.width
                        && src.height == self.height
                        && src.pixels.len() >= total
                    {
                        if let Some(src_slice) = src.pixels.get(..total) {
                            out.copy_from_slice(src_slice);
                            cleared = true;
                        }
                    }
                }
            }
        }
        if !cleared {
            if let Some(y_plane) = out.get_mut(..y_len) {
                y_plane.fill(16);
            }
            if let Some(uv_planes) = out.get_mut(y_len..total) {
                uv_planes.fill(128);
            }
        }

        for (layer_index, layer) in scene.layers.iter().enumerate() {
            if layer_index == 0 && cleared {
                continue;
            }
            match layer {
                Layer::Solid { color, opacity, .. } => {
                    blend_solid(out, w, h, *color, *opacity);
                }
                Layer::Video {
                    clip,
                    transform,
                    opacity,
                    crop,
                    stacked,
                    ..
                } => {
                    if *opacity <= 0.0 {
                        continue;
                    }
                    let Some(src) = clips.get(clip) else {
                        return Err(format!("cpu compositor missing decoded clip {clip}"));
                    };
                    if *stacked {
                        let t0 = std::time::Instant::now();
                        blend_stacked_video(out, w, h, src, transform, *opacity, crop);
                        self.stats.stacked_ns += t0.elapsed().as_nanos() as u64;
                    } else {
                        let t0 = std::time::Instant::now();
                        blend_video(
                            out,
                            w,
                            h,
                            src,
                            transform,
                            *opacity,
                            crop,
                            &mut self.scale_row,
                            &mut self.scale_rgba_row0,
                            &mut self.scale_rgba_row1,
                            &mut self.scale_x_taps,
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
                        blend_sprite(out, w, h, sprite, 1.0);
                        self.stats.text_blend_ns += t0.elapsed().as_nanos() as u64;
                        self.stats.text_hits += 1;
                    } else {
                        let t0 = std::time::Instant::now();
                        let sprite = self.rasterize_text(layer)?;
                        self.stats.text_raster_ns += t0.elapsed().as_nanos() as u64;
                        let t1 = std::time::Instant::now();
                        blend_sprite(out, w, h, &sprite, 1.0);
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
                        self.apply_blur(out, blur, *opacity);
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

    fn insert_sprite(&mut self, key: u64, sprite: TextSprite) {
        if self.sprites.len() >= MAX_SPRITES {
            if let Some((&oldest, _)) = self.sprites.iter().min_by_key(|(_, s)| s.last_used) {
                self.sprites.remove(&oldest);
            }
        }
        self.sprites.insert(key, sprite);
    }

    fn rasterize_text(&mut self, layer: &Layer) -> Result<TextSprite, String> {
        let (w, h) = (self.width, self.height);
        let renderer = match self.text_renderer.as_mut() {
            Some(r) => r,
            None => {
                let mut r = crate::render::new_renderer(w, h)?;
                r.set_see_through(true);
                self.text_renderer.insert(r)
            }
        };
        renderer.render(&Scene {
            width: w,
            height: h,
            layers: vec![layer.clone()],
        });
        let px = renderer.read_output()?;
        let (uw, uh) = (w as usize, h as usize);
        let row_bytes = uw * 4;
        let (mut l, mut t, mut r, mut b) = (uw, uh, 0usize, 0usize);
        for (y, line) in px.chunks_exact(row_bytes).enumerate() {
            let pixels = line.as_chunks::<4>().0;
            if let Some(first) = pixels.iter().position(|c| c[3] != 0) {
                let last = pixels.iter().rposition(|c| c[3] != 0).unwrap_or(first);
                l = l.min(first);
                t = t.min(y);
                r = r.max(last + 1);
                b = y + 1;
            }
        }
        if b == 0 {
            return Ok(TextSprite {
                x0: 0,
                y0: 0,
                w: 0,
                h: 0,
                y_off: Vec::new(),
                alpha: Vec::new(),
                u_off: Vec::new(),
                v_off: Vec::new(),
                uv_alpha: Vec::new(),
                last_used: self.clock,
            });
        }
        // Align crop box to even coordinates so 2x2 chroma cells align with the canvas.
        l &= !1;
        t &= !1;
        r = (r + 1).min(uw) & !1;
        b = (b + 1).min(uh) & !1;
        let sw = r.saturating_sub(l);
        let sh = b.saturating_sub(t);
        let mut y_off = vec![0i16; sw * sh];
        let mut alpha = vec![0u8; sw * sh];
        let uvw = sw / 2;
        let uvh = sh / 2;
        let mut u_off = vec![0i16; uvw * uvh];
        let mut v_off = vec![0i16; uvw * uvh];
        let mut uv_alpha = vec![0u8; uvw * uvh];

        for cy in 0..uvh {
            let py0 = t + cy * 2;
            let py1 = py0 + 1;
            let row0 = px
                .get(py0 * row_bytes..(py0 + 1) * row_bytes)
                .unwrap_or(&[]);
            let row1 = px
                .get(py1 * row_bytes..(py1 + 1) * row_bytes)
                .unwrap_or(&[]);
            for cx in 0..uvw {
                let px0 = (l + cx * 2) * 4;
                let p00 = row0.get(px0..px0 + 4).unwrap_or(&[0, 0, 0, 0]);
                let p01 = row0.get(px0 + 4..px0 + 8).unwrap_or(&[0, 0, 0, 0]);
                let p10 = row1.get(px0..px0 + 4).unwrap_or(&[0, 0, 0, 0]);
                let p11 = row1.get(px0 + 4..px0 + 8).unwrap_or(&[0, 0, 0, 0]);
                let quad = [(0, 0, p00), (0, 1, p01), (1, 0, p10), (1, 1, p11)];
                let (mut sr, mut sg, mut sb, mut sa) = (0i32, 0i32, 0i32, 0i32);
                for (dy, dx, p) in quad {
                    let pr = i32::from(p.first().copied().unwrap_or(0));
                    let pg = i32::from(p.get(1).copied().unwrap_or(0));
                    let pb = i32::from(p.get(2).copied().unwrap_or(0));
                    let pa = p.get(3).copied().unwrap_or(0);
                    let (yo, _, _) = premult_rgb_to_yuv_off(pr, pg, pb);
                    let dst_i = (cy * 2 + dy) * sw + cx * 2 + dx;
                    if let Some(slot) = y_off.get_mut(dst_i) {
                        *slot = yo;
                    }
                    if let Some(slot) = alpha.get_mut(dst_i) {
                        *slot = pa;
                    }
                    sr += pr;
                    sg += pg;
                    sb += pb;
                    sa += i32::from(pa);
                }
                let (_, uo, vo) =
                    premult_rgb_to_yuv_off((sr + 2) >> 2, (sg + 2) >> 2, (sb + 2) >> 2);
                let uvi = cy * uvw + cx;
                if let Some(slot) = u_off.get_mut(uvi) {
                    *slot = uo;
                }
                if let Some(slot) = v_off.get_mut(uvi) {
                    *slot = vo;
                }
                if let Some(slot) = uv_alpha.get_mut(uvi) {
                    *slot = ((sa + 2) >> 2).clamp(0, 255) as u8;
                }
            }
        }
        Ok(TextSprite {
            x0: l,
            y0: t,
            w: sw,
            h: sh,
            y_off,
            alpha,
            u_off,
            v_off,
            uv_alpha,
            last_used: self.clock,
        })
    }

    fn apply_blur(&mut self, out: &mut [u8], blur: &Blur, opacity: f32) {
        let w = self.width as usize;
        let h = self.height as usize;
        let y_len = w * h;
        let uvw = w / 2;
        let uvh = h / 2;
        let uv_len = uvw * uvh;
        if out.len() < y_len + 2 * uv_len {
            return;
        }
        let (y_plane, uv_rest) = out.split_at_mut(y_len);
        let (u_plane, v_plane) = uv_rest.split_at_mut(uv_len);
        blur_plane(
            y_plane,
            w,
            h,
            blur,
            opacity,
            1.0,
            &mut self.blur_src,
            &mut self.blur_tmp_a,
            &mut self.blur_tmp_b,
        );
        blur_plane(
            u_plane,
            uvw,
            uvh,
            blur,
            opacity,
            0.5,
            &mut self.blur_src,
            &mut self.blur_tmp_a,
            &mut self.blur_tmp_b,
        );
        blur_plane(
            v_plane,
            uvw,
            uvh,
            blur,
            opacity,
            0.5,
            &mut self.blur_src,
            &mut self.blur_tmp_a,
            &mut self.blur_tmp_b,
        );
    }

    fn apply_grade(&mut self, out: &mut [u8], g: &Grade, opacity: f32) {
        let w = self.width as usize;
        let h = self.height as usize;
        let y_len = w * h;
        let uvw = w / 2;
        let uvh = h / 2;
        let uv_len = uvw * uvh;
        if out.len() < y_len + 2 * uv_len {
            return;
        }
        let tbl = tables();
        let has_vignette =
            g.vignette != 0.0 || g.focus_exposure != 0.0 || g.vignette_saturation != 0.0;
        if has_vignette {
            let key = VignetteKey {
                w: self.width,
                h: self.height,
                at_x: g.vignette_x.to_bits(),
                at_y: g.vignette_y.to_bits(),
                size: g.vignette_size.to_bits(),
                aspect: g.vignette_aspect.to_bits(),
            };
            if self.vignette_key != Some(key) {
                self.vignette_falloff.resize(y_len, 0);
                let aspect = self.width as f32 / self.height as f32;
                let half_diag = (aspect * aspect + 1.0).sqrt() * 0.5;
                let denom = (half_diag * g.vignette_size.max(1e-4)).max(1e-6);
                let vig_aspect = g.vignette_aspect.max(1e-4);
                let inv_w = 1.0 / self.width as f32;
                let inv_h = 1.0 / self.height as f32;
                for (y, row) in self.vignette_falloff.chunks_exact_mut(w).enumerate() {
                    let uv_y = (y as f32 + 0.5) * inv_h;
                    let dy = (uv_y - 0.5) - g.vignette_y;
                    let dy2 = dy * dy;
                    for (x, slot) in row.iter_mut().enumerate() {
                        let uv_x = (x as f32 + 0.5) * inv_w;
                        let dx = ((uv_x - 0.5) * aspect - g.vignette_x) / vig_aspect;
                        let r = (dx * dx + dy2).sqrt() / denom;
                        *slot = (smoothstep(0.35, 1.0, r) * 4096.0)
                            .round()
                            .clamp(0.0, 4096.0) as u16;
                    }
                }
                self.vignette_key = Some(key);
            }
        }

        let op = opacity.clamp(0.0, 1.0);
        // Fast path 0: pure vignette darkening (no exposure/contrast/temp/sat/fade) — operates
        // directly in BT.709 YUV space with zero YUV<->RGB conversion (20x faster!).
        let pure_vignette = g.vignette != 0.0
            && g.exposure == 0.0
            && g.contrast == 0.0
            && g.temperature == 0.0
            && g.saturation == 0.0
            && g.focus_exposure == 0.0
            && g.vignette_saturation == 0.0
            && g.fade == 0.0;
        if pure_vignette {
            let vig_op_q12 = (g.vignette * op * 4096.0).round() as i32;
            let (y_plane, uv_rest) = out.split_at_mut(y_len);
            let (u_plane, v_plane) = uv_rest.split_at_mut(uv_len);
            for (y_px, &f) in y_plane.iter_mut().zip(self.vignette_falloff.iter()) {
                let vm = (4096 - ((vig_op_q12 * i32::from(f) + 2048) >> 12)).clamp(0, 4096);
                let y_off = (i32::from(*y_px) - 16).max(0);
                *y_px = (16 + ((y_off * vm + 2048) >> 12)).clamp(0, 255) as u8;
            }
            for ((vig_pair, u_row), v_row) in self
                .vignette_falloff
                .chunks_exact(w * 2)
                .zip(u_plane.chunks_exact_mut(uvw))
                .zip(v_plane.chunks_exact_mut(uvw))
            {
                let (vr0, vr1) = vig_pair.split_at(w);
                for ((([f00, f01], [f10, f11]), u_slot), v_slot) in vr0
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .zip(vr1.as_chunks::<2>().0.iter())
                    .zip(u_row.iter_mut())
                    .zip(v_row.iter_mut())
                {
                    let f =
                        (i32::from(*f00) + i32::from(*f01) + i32::from(*f10) + i32::from(*f11) + 2)
                            >> 2;
                    let vm = (4096 - ((vig_op_q12 * f + 2048) >> 12)).clamp(0, 4096);
                    let u_off = i32::from(*u_slot) - 128;
                    let v_off = i32::from(*v_slot) - 128;
                    *u_slot = (128 + ((u_off * vm + 2048) >> 12)).clamp(0, 255) as u8;
                    *v_slot = (128 + ((v_off * vm + 2048) >> 12)).clamp(0, 255) as u8;
                }
            }
            return;
        }

        let folded = !has_vignette && g.saturation == 0.0;
        let has_focus = g.focus_exposure != 0.0;
        let curve_key = GradeCurveKey {
            exposure: g.exposure.to_bits(),
            temperature: g.temperature.to_bits(),
            contrast: g.contrast.to_bits(),
            focus_exposure: g.focus_exposure.to_bits(),
            fade: g.fade.to_bits(),
            opacity: op.to_bits(),
            folded,
        };
        if self.grade_curves.as_ref().map(|c| c.key) != Some(curve_key) {
            let temps = [
                1.0 + 0.18 * g.temperature,
                1.0 + 0.02 * g.temperature,
                1.0 - 0.18 * g.temperature,
            ];
            let contrast_mul = 1.0 + g.contrast;
            let fade = g.fade;
            let buckets = if has_focus { 32usize } else { 1usize };
            let mut luts = Vec::with_capacity(buckets);
            for b in 0..buckets {
                let falloff = if has_focus {
                    b as f32 / (buckets - 1) as f32
                } else {
                    0.0
                };
                let exp_mul = (g.exposure + g.focus_exposure * (1.0 - falloff)).exp2();
                let mut rgb_lut = [[0i32; 256]; 3];
                for (lut, &temp) in rgb_lut.iter_mut().zip(&temps) {
                    for (i, slot) in lut.iter_mut().enumerate() {
                        let base = i as f32 / 255.0;
                        let lin = lut256(&tbl.srgb_to_lin, i as u8) * exp_mul * temp;
                        let mut s = lin_to_srgb_exact(lin.max(0.0));
                        s = (s - 0.5) * contrast_mul + 0.5;
                        if folded {
                            if fade > 0.0 {
                                s = s + ((0.07 + s * 0.82) - s) * fade;
                            }
                            s = s.max(0.0);
                            if op < 1.0 {
                                s = base + (s - base) * op;
                            }
                            s = s.clamp(0.0, 1.0);
                        }
                        *slot = (s * 4096.0).round() as i32;
                    }
                }
                luts.push(rgb_lut);
            }
            self.grade_curves = Some(GradeCurves {
                key: curve_key,
                luts,
            });
        }
        let Some(curves) = self.grade_curves.as_ref() else {
            return;
        };

        let (y_plane, uv_rest) = out.split_at_mut(y_len);
        let (u_plane, v_plane) = uv_rest.split_at_mut(uv_len);

        // Fast path: no vignette and no saturation change — every channel is a direct 256-entry LUT.
        if folded {
            let Some([r_lut, g_lut, b_lut]) = curves.luts.first() else {
                return;
            };
            for ((y_pair, u_row), v_row) in y_plane
                .chunks_exact_mut(w * 2)
                .zip(u_plane.chunks_exact_mut(uvw))
                .zip(v_plane.chunks_exact_mut(uvw))
            {
                let (row0, row1) = y_pair.split_at_mut(w);
                for ((([y00, y01], [y10, y11]), u_slot), v_slot) in row0
                    .as_chunks_mut::<2>()
                    .0
                    .iter_mut()
                    .zip(row1.as_chunks_mut::<2>().0.iter_mut())
                    .zip(u_row.iter_mut())
                    .zip(v_row.iter_mut())
                {
                    let cb = *u_slot;
                    let cr = *v_slot;
                    let dr = lut256(&tbl.cr_r_q10, cr) + 512;
                    let dg = lut256(&tbl.cb_g_q10, cb) + lut256(&tbl.cr_g_q10, cr) + 512;
                    let db = lut256(&tbl.cb_b_q10, cb) + 512;
                    let (mut ar, mut ag, mut ab) = (0i32, 0i32, 0i32);
                    for px in [y00, y01, y10, y11] {
                        let yq = lut256(&tbl.y_q10, *px);
                        let ri = ((yq + dr) >> 10).clamp(0, 255) as u8;
                        let gi = ((yq + dg) >> 10).clamp(0, 255) as u8;
                        let bi = ((yq + db) >> 10).clamp(0, 255) as u8;
                        let sr = lut256(r_lut, ri);
                        let sg = lut256(g_lut, gi);
                        let sb = lut256(b_lut, bi);
                        // BT.709 Y = 16 + 219 * (0.2126*r + 0.7152*g + 0.0722*b), r/g/b in Q12.
                        // (219 * 256) = 56064; * 0.2126 = 11919, 0.7152 = 40097, 0.0722 = 4048.
                        let y_out = 16 + ((11919 * sr + 40097 * sg + 4048 * sb + 524_288) >> 20);
                        *px = y_out.clamp(0, 255) as u8;
                        ar += sr;
                        ag += sg;
                        ab += sb;
                    }
                    // Mean RGB in Q12 = (ar + 2) >> 2.
                    let mr = (ar + 2) >> 2;
                    let mg = (ag + 2) >> 2;
                    let mb = (ab + 2) >> 2;
                    let u_out = 128 + ((-6570 * mr - 22104 * mg + 28674 * mb + 524_288) >> 20);
                    let v_out = 128 + ((28674 * mr - 26046 * mg - 2628 * mb + 524_288) >> 20);
                    *u_slot = u_out.clamp(0, 255) as u8;
                    *v_slot = v_out.clamp(0, 255) as u8;
                }
            }
            return;
        }

        // General integer LUT path (saturation, vignette, focus_exposure, fade, opacity).
        let base_sat_q10 = ((1.0 + g.saturation) * 1024.0).round() as i32;
        let vig_sat_q10 = (g.vignette_saturation * 1024.0).round() as i32;
        let vig_q12 = (g.vignette * 4096.0).round() as i32;
        let fade_q10 = (g.fade.clamp(0.0, 1.0) * 1024.0).round() as i32;
        let has_fade = g.fade > 0.0;
        let op_q10 = (op * 1024.0).round() as i32;
        let has_op = op < 1.0;
        let has_vig_dim = g.vignette != 0.0;
        let has_vig_sat = g.vignette_saturation != 0.0;
        let fade_const = (0.07 * 4096.0) as i32; // 287 in Q12

        // Fast path 2: common saturation + vignette (no focus_exposure/fade/opacity/vig_sat).
        // Zero branches and zero `.get()` bounds checks inside the 2M-pixel loop.
        if !has_focus && !has_fade && !has_op && !has_vig_sat && has_vig_dim {
            let Some([r_lut, g_lut, b_lut]) = curves.luts.first() else {
                return;
            };
            let sat = base_sat_q10.max(0);
            for (((y_pair, vig_pair), u_row), v_row) in y_plane
                .chunks_exact_mut(w * 2)
                .zip(self.vignette_falloff.chunks_exact(w * 2))
                .zip(u_plane.chunks_exact_mut(uvw))
                .zip(v_plane.chunks_exact_mut(uvw))
            {
                let (row0, row1) = y_pair.split_at_mut(w);
                let (vr0, vr1) = vig_pair.split_at(w);
                for (((([y00, y01], [y10, y11]), ([f00, f01], [f10, f11])), u_slot), v_slot) in row0
                    .as_chunks_mut::<2>()
                    .0
                    .iter_mut()
                    .zip(row1.as_chunks_mut::<2>().0.iter_mut())
                    .zip(
                        vr0.as_chunks::<2>()
                            .0
                            .iter()
                            .zip(vr1.as_chunks::<2>().0.iter()),
                    )
                    .zip(u_row.iter_mut())
                    .zip(v_row.iter_mut())
                {
                    let cb = *u_slot;
                    let cr = *v_slot;
                    let dr = lut256(&tbl.cr_r_q10, cr) + 512;
                    let dg = lut256(&tbl.cb_g_q10, cb) + lut256(&tbl.cr_g_q10, cr) + 512;
                    let db = lut256(&tbl.cb_b_q10, cb) + 512;
                    let (mut ar, mut ag, mut ab) = (0i32, 0i32, 0i32);
                    for (px, f) in [
                        (y00, i32::from(*f00)),
                        (y01, i32::from(*f01)),
                        (y10, i32::from(*f10)),
                        (y11, i32::from(*f11)),
                    ] {
                        let yq = lut256(&tbl.y_q10, *px);
                        let ri = ((yq + dr) >> 10).clamp(0, 255) as u8;
                        let gi = ((yq + dg) >> 10).clamp(0, 255) as u8;
                        let bi = ((yq + db) >> 10).clamp(0, 255) as u8;
                        let mut sr = lut256(r_lut, ri);
                        let mut sg = lut256(g_lut, gi);
                        let mut sb = lut256(b_lut, bi);
                        let luma = (218 * sr + 732 * sg + 74 * sb + 512) >> 10;
                        sr = luma + (((sr - luma) * sat + 512) >> 10);
                        sg = luma + (((sg - luma) * sat + 512) >> 10);
                        sb = luma + (((sb - luma) * sat + 512) >> 10);
                        let vm = 4096 - ((vig_q12 * f + 2048) >> 12);
                        sr = ((sr * vm + 2048) >> 12).clamp(0, 4096);
                        sg = ((sg * vm + 2048) >> 12).clamp(0, 4096);
                        sb = ((sb * vm + 2048) >> 12).clamp(0, 4096);
                        let y_out = 16 + ((11919 * sr + 40097 * sg + 4048 * sb + 524_288) >> 20);
                        *px = y_out.clamp(0, 255) as u8;
                        ar += sr;
                        ag += sg;
                        ab += sb;
                    }
                    let mr = (ar + 2) >> 2;
                    let mg = (ag + 2) >> 2;
                    let mb = (ab + 2) >> 2;
                    let u_out = 128 + ((-6570 * mr - 22104 * mg + 28674 * mb + 524_288) >> 20);
                    let v_out = 128 + ((28674 * mr - 26046 * mg - 2628 * mb + 524_288) >> 20);
                    *u_slot = u_out.clamp(0, 255) as u8;
                    *v_slot = v_out.clamp(0, 255) as u8;
                }
            }
            return;
        }

        for (cy, ((y_pair, u_row), v_row)) in y_plane
            .chunks_exact_mut(w * 2)
            .zip(u_plane.chunks_exact_mut(uvw))
            .zip(v_plane.chunks_exact_mut(uvw))
            .enumerate()
        {
            let (row0, row1) = y_pair.split_at_mut(w);
            let vig_row0 = if has_vignette {
                self.vignette_falloff.get(cy * 2 * w..cy * 2 * w + w)
            } else {
                None
            };
            let vig_row1 = if has_vignette {
                self.vignette_falloff
                    .get((cy * 2 + 1) * w..(cy * 2 + 1) * w + w)
            } else {
                None
            };
            for (cx, ((([y00, y01], [y10, y11]), u_slot), v_slot)) in row0
                .as_chunks_mut::<2>()
                .0
                .iter_mut()
                .zip(row1.as_chunks_mut::<2>().0.iter_mut())
                .zip(u_row.iter_mut())
                .zip(v_row.iter_mut())
                .enumerate()
            {
                let cb = *u_slot;
                let cr = *v_slot;
                let dr = lut256(&tbl.cr_r_q10, cr) + 512;
                let dg = lut256(&tbl.cb_g_q10, cb) + lut256(&tbl.cr_g_q10, cr) + 512;
                let db = lut256(&tbl.cb_b_q10, cb) + 512;
                let x0 = cx * 2;
                let f_vals = match (vig_row0, vig_row1) {
                    (Some(vr0), Some(vr1)) => [
                        i32::from(vr0.get(x0).copied().unwrap_or(0)),
                        i32::from(vr0.get(x0 + 1).copied().unwrap_or(0)),
                        i32::from(vr1.get(x0).copied().unwrap_or(0)),
                        i32::from(vr1.get(x0 + 1).copied().unwrap_or(0)),
                    ],
                    _ => [0; 4],
                };
                let (mut ar, mut ag, mut ab) = (0i32, 0i32, 0i32);
                let pxs = [y00, y01, y10, y11];
                let Some(default_lut) = curves.luts.first() else {
                    return;
                };
                for (px, falloff) in pxs.into_iter().zip(f_vals) {
                    let yq = lut256(&tbl.y_q10, *px);
                    let ri = ((yq + dr) >> 10).clamp(0, 255) as u8;
                    let gi = ((yq + dg) >> 10).clamp(0, 255) as u8;
                    let bi = ((yq + db) >> 10).clamp(0, 255) as u8;
                    let bucket = if has_focus {
                        ((falloff * 31 + 2048) >> 12).clamp(0, 31) as usize
                    } else {
                        0
                    };
                    let [r_lut, g_lut, b_lut] = curves.luts.get(bucket).unwrap_or(default_lut);
                    let mut sr = lut256(r_lut, ri);
                    let mut sg = lut256(g_lut, gi);
                    let mut sb = lut256(b_lut, bi);

                    let sat = if has_vig_sat {
                        (base_sat_q10 + ((vig_sat_q10 * falloff + 2048) >> 12)).max(0)
                    } else {
                        base_sat_q10.max(0)
                    };
                    if sat != 1024 {
                        let luma = (218 * sr + 732 * sg + 74 * sb + 512) >> 10;
                        sr = luma + (((sr - luma) * sat + 512) >> 10);
                        sg = luma + (((sg - luma) * sat + 512) >> 10);
                        sb = luma + (((sb - luma) * sat + 512) >> 10);
                    }
                    if has_vig_dim {
                        let vm = 4096 - ((vig_q12 * falloff + 2048) >> 12);
                        sr = (sr * vm + 2048) >> 12;
                        sg = (sg * vm + 2048) >> 12;
                        sb = (sb * vm + 2048) >> 12;
                    }
                    if has_fade {
                        let fr = fade_const + ((sr * 840 + 512) >> 10);
                        let fg = fade_const + ((sg * 840 + 512) >> 10);
                        let fb = fade_const + ((sb * 840 + 512) >> 10);
                        sr += ((fr - sr) * fade_q10 + 512) >> 10;
                        sg += ((fg - sg) * fade_q10 + 512) >> 10;
                        sb += ((fb - sb) * fade_q10 + 512) >> 10;
                    }
                    sr = sr.max(0);
                    sg = sg.max(0);
                    sb = sb.max(0);
                    if has_op {
                        let br = (i32::from(ri) * 4096 + 127) / 255;
                        let bg = (i32::from(gi) * 4096 + 127) / 255;
                        let bb = (i32::from(bi) * 4096 + 127) / 255;
                        sr = br + (((sr - br) * op_q10 + 512) >> 10);
                        sg = bg + (((sg - bg) * op_q10 + 512) >> 10);
                        sb = bb + (((sb - bb) * op_q10 + 512) >> 10);
                    }
                    sr = sr.clamp(0, 4096);
                    sg = sg.clamp(0, 4096);
                    sb = sb.clamp(0, 4096);
                    let y_out = 16 + ((11919 * sr + 40097 * sg + 4048 * sb + 524_288) >> 20);
                    *px = y_out.clamp(0, 255) as u8;
                    ar += sr;
                    ag += sg;
                    ab += sb;
                }
                let mr = (ar + 2) >> 2;
                let mg = (ag + 2) >> 2;
                let mb = (ab + 2) >> 2;
                let u_out = 128 + ((-6570 * mr - 22104 * mg + 28674 * mb + 524_288) >> 20);
                let v_out = 128 + ((28674 * mr - 26046 * mg - 2628 * mb + 524_288) >> 20);
                *u_slot = u_out.clamp(0, 255) as u8;
                *v_slot = v_out.clamp(0, 255) as u8;
            }
        }
    }
}

fn text_cache_key(layer: &Layer) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    if let Layer::Text {
        clip,
        text,
        style,
        transform,
        animation,
        local_frame,
        opacity,
        shown_glyphs,
    } = layer
    {
        clip.hash(&mut h);
        text.hash(&mut h);
        shown_glyphs.hash(&mut h);
        transform.x.to_bits().hash(&mut h);
        transform.y.to_bits().hash(&mut h);
        transform.scale.to_bits().hash(&mut h);
        transform.rotation.to_bits().hash(&mut h);
        opacity.to_bits().hash(&mut h);
        let reveal = match animation.preset {
            TextPreset::None | TextPreset::Word | TextPreset::Words => 0.0,
            _ => {
                animation.duration.max(1.0)
                    + animation.stagger.max(0.0) * text.chars().count() as f32
            }
        };
        let settled = style
            .leader
            .as_ref()
            .map_or(reveal, |l| l.draw + l.fade.max(reveal));
        local_frame.min(settled).to_bits().hash(&mut h);
        if let Ok(style_json) = serde_json::to_string(style) {
            style_json.hash(&mut h);
        }
        if let Ok(anim_json) = serde_json::to_string(animation) {
            anim_json.hash(&mut h);
        }
    }
    h.finish()
}

fn blend_solid(out: &mut [u8], w: usize, h: usize, color: Rgba, opacity: f32) {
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
    let y_len = w * h;
    let uv_len = (w / 2) * (h / 2);
    if a >= 1.0 - 1e-4 {
        if let Some(y_plane) = out.get_mut(..y_len) {
            y_plane.fill(fy);
        }
        if let Some(u_plane) = out.get_mut(y_len..y_len + uv_len) {
            u_plane.fill(fu);
        }
        if let Some(v_plane) = out.get_mut(y_len + uv_len..y_len + 2 * uv_len) {
            v_plane.fill(fv);
        }
        return;
    }
    let ai = (a * 256.0).round() as i32;
    let inv = 256 - ai;
    if let Some(y_plane) = out.get_mut(..y_len) {
        let fy_i = i32::from(fy) * ai;
        for px in y_plane {
            *px = ((fy_i + i32::from(*px) * inv + 128) >> 8).clamp(0, 255) as u8;
        }
    }
    if let Some(u_plane) = out.get_mut(y_len..y_len + uv_len) {
        let fu_i = i32::from(fu) * ai;
        for px in u_plane {
            *px = ((fu_i + i32::from(*px) * inv + 128) >> 8).clamp(0, 255) as u8;
        }
    }
    if let Some(v_plane) = out.get_mut(y_len + uv_len..y_len + 2 * uv_len) {
        let fv_i = i32::from(fv) * ai;
        for px in v_plane {
            *px = ((fv_i + i32::from(*px) * inv + 128) >> 8).clamp(0, 255) as u8;
        }
    }
}

/// Destination rectangle on the output canvas and source UV bounds, matching `edit-render`.
struct Placement {
    dx0: usize,
    dy0: usize,
    dx1: usize,
    dy1: usize,
    left: f32,
    top: f32,
    inv_w: f32,
    inv_h: f32,
    u0: f32,
    v0: f32,
    du: f32,
    dv: f32,
}

fn compute_placement(
    canvas_w: usize,
    canvas_h: usize,
    src_w: u32,
    picture_h: u32,
    transform: &Transform,
    crop: &Crop,
) -> Option<Placement> {
    let cw = canvas_w as f32;
    let ch = canvas_h as f32;
    let fit = (cw / src_w as f32).min(ch / picture_h as f32);
    let size_w = src_w as f32 * fit;
    let size_h = picture_h as f32 * fit;
    let kept_w = (1.0 - crop.left - crop.right).max(0.01);
    let kept_h = (1.0 - crop.top - crop.bottom).max(0.01);
    let shift_x = (crop.left - crop.right) * 0.5 * size_w * transform.scale;
    let shift_y = (crop.top - crop.bottom) * 0.5 * size_h * transform.scale;
    let cx = cw * 0.5 + transform.x + shift_x;
    let cy = ch * 0.5 + transform.y + shift_y;
    let quad_w = size_w * kept_w * transform.scale;
    let quad_h = size_h * kept_h * transform.scale;
    if quad_w <= 0.0 || quad_h <= 0.0 {
        return None;
    }
    let left = cx - quad_w * 0.5;
    let top = cy - quad_h * 0.5;
    let dx0 = left.floor().clamp(0.0, cw) as usize;
    let dy0 = top.floor().clamp(0.0, ch) as usize;
    let dx1 = (left + quad_w).ceil().clamp(0.0, cw) as usize;
    let dy1 = (top + quad_h).ceil().clamp(0.0, ch) as usize;
    if dx1 <= dx0 || dy1 <= dy0 {
        return None;
    }
    Some(Placement {
        dx0,
        dy0,
        dx1,
        dy1,
        left,
        top,
        inv_w: 1.0 / quad_w,
        inv_h: 1.0 / quad_h,
        u0: crop.left,
        v0: crop.top,
        du: (1.0 - crop.right) - crop.left,
        dv: (1.0 - crop.bottom) - crop.top,
    })
}

#[inline]
fn sample_plane_bilinear(plane: &[u8], sw: usize, sh: usize, fx: f32, fy: f32) -> i32 {
    let x = fx.clamp(0.0, (sw.saturating_sub(1)) as f32);
    let y = fy.clamp(0.0, (sh.saturating_sub(1)) as f32);
    let x0 = x as usize;
    let y0 = y as usize;
    let x1 = (x0 + 1).min(sw.saturating_sub(1));
    let y1 = (y0 + 1).min(sh.saturating_sub(1));
    let wx = ((x - x0 as f32) * 256.0) as i32;
    let wy = ((y - y0 as f32) * 256.0) as i32;
    let r0 = y0 * sw;
    let r1 = y1 * sw;
    let p00 = i32::from(plane.get(r0 + x0).copied().unwrap_or(0));
    let p10 = i32::from(plane.get(r0 + x1).copied().unwrap_or(0));
    let p01 = i32::from(plane.get(r1 + x0).copied().unwrap_or(0));
    let p11 = i32::from(plane.get(r1 + x1).copied().unwrap_or(0));
    let top = (p00 * (256 - wx) + p10 * wx + 128) >> 8;
    let bot = (p01 * (256 - wx) + p11 * wx + 128) >> 8;
    (top * (256 - wy) + bot * wy + 128) >> 8
}

/// Horizontal bilinear resampling from an L1-resident `src_row` using pre-validated
/// `(x0, wx)` taps where `x0 + 1 < src_row.len()` is guaranteed for every tap.
#[inline]
#[allow(clippy::indexing_slicing)]
fn scale_row_horiz(
    src_row: &[u8],
    dst_slice: &mut [u8],
    taps: &[(u16, u16)],
    op_i: i32,
    inv_i: i32,
) {
    let n = src_row.len();
    if n < 2 || dst_slice.len() != taps.len() {
        return;
    }
    if op_i >= 256 {
        let (dst_chunks, dst_rem) = dst_slice.as_chunks_mut::<4>();
        let (tap_chunks, tap_rem) = taps.as_chunks::<4>();
        for (dc, tc) in dst_chunks.iter_mut().zip(tap_chunks.iter()) {
            let i0 = usize::from(tc[0].0);
            let w0 = i32::from(tc[0].1);
            let i1 = usize::from(tc[1].0);
            let w1 = i32::from(tc[1].1);
            let i2 = usize::from(tc[2].0);
            let w2 = i32::from(tc[2].1);
            let i3 = usize::from(tc[3].0);
            let w3 = i32::from(tc[3].1);
            dc[0] = ((i32::from(src_row[i0]) * (256 - w0) + i32::from(src_row[i0 + 1]) * w0 + 128)
                >> 8) as u8;
            dc[1] = ((i32::from(src_row[i1]) * (256 - w1) + i32::from(src_row[i1 + 1]) * w1 + 128)
                >> 8) as u8;
            dc[2] = ((i32::from(src_row[i2]) * (256 - w2) + i32::from(src_row[i2 + 1]) * w2 + 128)
                >> 8) as u8;
            dc[3] = ((i32::from(src_row[i3]) * (256 - w3) + i32::from(src_row[i3 + 1]) * w3 + 128)
                >> 8) as u8;
        }
        for (dst, &(x0_u16, wx_u16)) in dst_rem.iter_mut().zip(tap_rem.iter()) {
            let x0 = usize::from(x0_u16);
            let wx = i32::from(wx_u16);
            let p0 = i32::from(src_row[x0]);
            let p1 = i32::from(src_row[x0 + 1]);
            *dst = ((p0 * (256 - wx) + p1 * wx + 128) >> 8) as u8;
        }
    } else {
        for (dst, &(x0_u16, wx_u16)) in dst_slice.iter_mut().zip(taps.iter()) {
            let x0 = usize::from(x0_u16);
            let wx = i32::from(wx_u16);
            let p0 = i32::from(src_row[x0]);
            let p1 = i32::from(src_row[x0 + 1]);
            let sv = (p0 * (256 - wx) + p1 * wx + 128) >> 8;
            *dst = ((sv * op_i + i32::from(*dst) * inv_i + 128) >> 8) as u8;
        }
    }
}

/// Separable 2-pass bilinear scale+blend of a single 8-bit plane (`sw x sh` -> `w x h`).
/// Step 1 vertically blends the two source rows sequentially (auto-vectorized) into `row_tmp`;
/// Step 2 horizontally resamples from L1-resident `row_tmp` with zero per-pixel float math.
#[allow(clippy::too_many_arguments)]
fn scale_blend_plane(
    src: &[u8],
    sw: usize,
    sh: usize,
    dst: &mut [u8],
    w: usize,
    h: usize,
    pl: &Placement,
    chroma: bool,
    op_i: i32,
    inv_i: i32,
    row_tmp: &mut Vec<u8>,
    x_taps: &mut Vec<(u16, u16)>,
) {
    let (dx0_bound, dx1_bound, dy0_bound, dy1_bound) = if chroma {
        (
            pl.dx0 / 2,
            pl.dx1.div_ceil(2).min(w),
            pl.dy0 / 2,
            pl.dy1.div_ceil(2).min(h),
        )
    } else {
        (pl.dx0, pl.dx1.min(w), pl.dy0, pl.dy1.min(h))
    };
    if dx1_bound <= dx0_bound || dy1_bound <= dy0_bound || sw < 2 || sh == 0 {
        return;
    }
    x_taps.clear();
    let max_x0 = sw - 2;
    let mut active_dx0 = dx1_bound;
    let mut active_dx1 = dx0_bound;
    for dx in dx0_bound..dx1_bound {
        let px_center = if chroma {
            dx as f32 * 2.0 + 1.0
        } else {
            dx as f32 + 0.5
        };
        let u = pl.u0 + ((px_center - pl.left) * pl.inv_w) * pl.du;
        if !(0.0..=1.0).contains(&u) {
            continue;
        }
        if active_dx0 == dx1_bound {
            active_dx0 = dx;
        }
        active_dx1 = dx + 1;
        let fx = (u * sw as f32 - 0.5).clamp(0.0, (sw - 1) as f32);
        let raw_x0 = fx as usize;
        let (x0, wx) = if raw_x0 >= sw - 1 {
            (max_x0, 256u16)
        } else {
            (raw_x0, ((fx - raw_x0 as f32) * 256.0) as u16)
        };
        x_taps.push((x0.min(u16::MAX as usize) as u16, wx));
    }
    if x_taps.is_empty() || active_dx1 <= active_dx0 || x_taps.len() != active_dx1 - active_dx0 {
        return;
    }
    row_tmp.resize(sw, 0);
    let last_y = sh.saturating_sub(1);
    for dy in dy0_bound..dy1_bound {
        let py_center = if chroma {
            dy as f32 * 2.0 + 1.0
        } else {
            dy as f32 + 0.5
        };
        let v = pl.v0 + ((py_center - pl.top) * pl.inv_h) * pl.dv;
        if !(0.0..=1.0).contains(&v) {
            continue;
        }
        let fy = (v * sh as f32 - 0.5).clamp(0.0, last_y as f32);
        let y0 = fy as usize;
        let y1 = (y0 + 1).min(last_y);
        let wy = ((fy - y0 as f32) * 256.0) as i32;
        let (Some(r0), Some(dst_row)) = (
            src.get(y0 * sw..(y0 + 1) * sw),
            dst.get_mut(dy * w + active_dx0..dy * w + active_dx1),
        ) else {
            continue;
        };
        let src_line: &[u8] = if y0 == y1 || wy == 0 {
            r0
        } else if wy >= 256 {
            let Some(r1) = src.get(y1 * sw..(y1 + 1) * sw) else {
                continue;
            };
            r1
        } else {
            let Some(r1) = src.get(y1 * sw..(y1 + 1) * sw) else {
                continue;
            };
            let inv_wy = 256 - wy;
            for ((out_b, &a), &b) in row_tmp.iter_mut().zip(r0.iter()).zip(r1.iter()) {
                *out_b = ((i32::from(a) * inv_wy + i32::from(b) * wy + 128) >> 8) as u8;
            }
            row_tmp.as_slice()
        };
        scale_row_horiz(src_line, dst_row, x_taps, op_i, inv_i);
    }
}

/// Horizontal bilinear resampling of an RGBA/BGRA row from L1-resident `src_line` into
/// tightly packed `[R, G, B, A]` pixels using pre-validated `(x0, wx)` taps (`x0 + 1 < sw`).
#[inline]
#[allow(clippy::indexing_slicing)]
fn resample_rgba_horiz<const IS_BGRA: bool>(
    src_line: &[u8],
    dst_rgba: &mut [u8],
    taps: &[(u16, u16)],
) {
    let (dst_px, _) = dst_rgba.as_chunks_mut::<4>();
    if dst_px.len() != taps.len() || src_line.len() < 8 {
        return;
    }
    for (out_px, &(x0_u16, wx_u16)) in dst_px.iter_mut().zip(taps.iter()) {
        let i = usize::from(x0_u16) * 4;
        let wx = i32::from(wx_u16);
        let inv = 256 - wx;
        let c0 =
            ((i32::from(src_line[i]) * inv + i32::from(src_line[i + 4]) * wx + 128) >> 8) as u8;
        let c1 =
            ((i32::from(src_line[i + 1]) * inv + i32::from(src_line[i + 5]) * wx + 128) >> 8) as u8;
        let c2 =
            ((i32::from(src_line[i + 2]) * inv + i32::from(src_line[i + 6]) * wx + 128) >> 8) as u8;
        let c3 =
            ((i32::from(src_line[i + 3]) * inv + i32::from(src_line[i + 7]) * wx + 128) >> 8) as u8;
        *out_px = if IS_BGRA {
            [c2, c1, c0, c3]
        } else {
            [c0, c1, c2, c3]
        };
    }
}

/// Resamples one destination row `dy` from a BGRA/RGBA source frame into `dst_rgba`
/// (packed `[R, G, B, A]` for `active_dx0..active_dx1`). Returns `true` if `dy` is active.
#[allow(clippy::too_many_arguments)]
fn resample_rgba_row(
    src_bytes: &[u8],
    sw: usize,
    sh: usize,
    is_bgra: bool,
    pl: &Placement,
    dy: usize,
    h: usize,
    taps: &[(u16, u16)],
    vert_tmp: &mut Vec<u8>,
    dst_rgba: &mut Vec<u8>,
) -> bool {
    if dy < pl.dy0 || dy >= pl.dy1 || dy >= h {
        return false;
    }
    let v = pl.v0 + ((dy as f32 + 0.5 - pl.top) * pl.inv_h) * pl.dv;
    if !(0.0..=1.0).contains(&v) {
        return false;
    }
    let last_y = sh.saturating_sub(1);
    let fy = (v * sh as f32 - 0.5).clamp(0.0, last_y as f32);
    let y0 = fy as usize;
    let y1 = (y0 + 1).min(last_y);
    let wy = ((fy - y0 as f32) * 256.0) as i32;
    let row_stride = sw * 4;
    let Some(r0) = src_bytes.get(y0 * row_stride..(y0 + 1) * row_stride) else {
        return false;
    };
    let src_line: &[u8] = if y0 == y1 || wy == 0 {
        r0
    } else if wy >= 256 {
        let Some(r1) = src_bytes.get(y1 * row_stride..(y1 + 1) * row_stride) else {
            return false;
        };
        r1
    } else {
        let Some(r1) = src_bytes.get(y1 * row_stride..(y1 + 1) * row_stride) else {
            return false;
        };
        vert_tmp.resize(row_stride, 0);
        let inv_wy = 256 - wy;
        for ((out_b, &a), &b) in vert_tmp.iter_mut().zip(r0.iter()).zip(r1.iter()) {
            *out_b = ((i32::from(a) * inv_wy + i32::from(b) * wy + 128) >> 8) as u8;
        }
        vert_tmp.as_slice()
    };
    dst_rgba.resize(taps.len() * 4, 0);
    if is_bgra {
        resample_rgba_horiz::<true>(src_line, dst_rgba, taps);
    } else {
        resample_rgba_horiz::<false>(src_line, dst_rgba, taps);
    }
    true
}

/// Blends a single edge/partial 2x2 cell (`cdx`, `cdy`) from 1..=4 resampled `[R, G, B, A]` pixels.
#[allow(clippy::too_many_arguments)]
fn blend_rgba_cell(
    y_out: &mut [u8],
    u_out: &mut [u8],
    v_out: &mut [u8],
    w: usize,
    uvw: usize,
    cdx: usize,
    cdy: usize,
    active_dx0: usize,
    active_dx1: usize,
    row0: Option<&[u8]>,
    row1: Option<&[u8]>,
    op_i: i32,
) {
    let dx0 = cdx * 2;
    let dy0 = cdy * 2;
    let (mut sr, mut sg, mut sb, mut sa, mut cnt) = (0i32, 0i32, 0i32, 0i32, 0i32);
    for (dy, row_opt) in [(dy0, row0), (dy0 + 1, row1)] {
        let Some(row) = row_opt else {
            continue;
        };
        for dx in [dx0, dx0 + 1] {
            if dx < active_dx0 || dx >= active_dx1 {
                continue;
            }
            let off = (dx - active_dx0) * 4;
            let Some([r_u, g_u, b_u, a_u]) = row
                .get(off..off + 4)
                .and_then(|s| <[u8; 4]>::try_from(s).ok())
            else {
                continue;
            };
            let (r, g, b, a) = (
                i32::from(r_u),
                i32::from(g_u),
                i32::from(b_u),
                i32::from(a_u),
            );
            let eff_a = (a * op_i + 128) >> 8;
            if eff_a > 0 {
                let yv = (16 + ((11966 * r + 40255 * g + 4064 * b + 32768) >> 16)).clamp(0, 255);
                if let Some(slot) = y_out.get_mut(dy * w + dx) {
                    *slot = if eff_a >= 255 {
                        yv as u8
                    } else {
                        ((yv * eff_a + i32::from(*slot) * (255 - eff_a) + 127) / 255).clamp(0, 255)
                            as u8
                    };
                }
            }
            sr += r;
            sg += g;
            sb += b;
            sa += eff_a;
            cnt += 1;
        }
    }
    if cnt > 0 && sa > 0 {
        let mr = sr / cnt;
        let mg = sg / cnt;
        let mb = sb / cnt;
        let ma = sa / cnt;
        let uv_u = (128 + ((-6596 * mr - 22191 * mg + 28787 * mb + 32768) >> 16)).clamp(0, 255);
        let uv_v = (128 + ((28787 * mr - 26149 * mg - 2638 * mb + 32768) >> 16)).clamp(0, 255);
        let uvi = cdy * uvw + cdx;
        if let Some(slot) = u_out.get_mut(uvi) {
            *slot = if ma >= 255 {
                uv_u as u8
            } else {
                ((uv_u * ma + i32::from(*slot) * (255 - ma) + 127) / 255).clamp(0, 255) as u8
            };
        }
        if let Some(slot) = v_out.get_mut(uvi) {
            *slot = if ma >= 255 {
                uv_v as u8
            } else {
                ((uv_v * ma + i32::from(*slot) * (255 - ma) + 127) / 255).clamp(0, 255) as u8
            };
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn blend_video(
    out: &mut [u8],
    w: usize,
    h: usize,
    src: &CpuFrame,
    transform: &Transform,
    opacity: f32,
    crop: &Crop,
    scale_row: &mut Vec<u8>,
    scale_rgba_row0: &mut Vec<u8>,
    scale_rgba_row1: &mut Vec<u8>,
    scale_x_taps: &mut Vec<(u16, u16)>,
) {
    let Some(pl) = compute_placement(w, h, src.width, src.height, transform, crop) else {
        return;
    };
    let y_len = w * h;
    let uvw = w / 2;
    let uvh = h / 2;
    let uv_len = uvw * uvh;
    let op = opacity.clamp(0.0, 1.0);
    let op_i = (op * 256.0).round() as i32;
    let inv_i = 256 - op_i;

    if src.order == Order::Yuv420 {
        let sw = src.width as usize;
        let sh = src.height as usize;
        let sy_len = sw * sh;
        let suvw = sw / 2;
        let suvh = sh / 2;
        let suv_len = suvw * suvh;
        let (Some(sy), Some(su), Some(sv)) = (
            src.pixels.get(..sy_len),
            src.pixels.get(sy_len..sy_len + suv_len),
            src.pixels.get(sy_len + suv_len..sy_len + 2 * suv_len),
        ) else {
            return;
        };
        let (y_out, uv_rest) = out.split_at_mut(y_len);
        let (u_out, v_out) = uv_rest.split_at_mut(uv_len);
        let exact = sw == w && sh == h && is_identity_transform(transform) && crop.is_none();
        if exact {
            if op_i >= 256 {
                y_out.copy_from_slice(sy);
                u_out.copy_from_slice(su);
                v_out.copy_from_slice(sv);
            } else {
                for (d, &s) in y_out.iter_mut().zip(sy) {
                    *d = ((i32::from(s) * op_i + i32::from(*d) * inv_i + 128) >> 8) as u8;
                }
                for (d, &s) in u_out.iter_mut().zip(su) {
                    *d = ((i32::from(s) * op_i + i32::from(*d) * inv_i + 128) >> 8) as u8;
                }
                for (d, &s) in v_out.iter_mut().zip(sv) {
                    *d = ((i32::from(s) * op_i + i32::from(*d) * inv_i + 128) >> 8) as u8;
                }
            }
            return;
        }
        // Separable 2-pass YUV420 scaling (fast AVX2/NEON vertical blend + L1 horizontal taps).
        scale_blend_plane(
            sy,
            sw,
            sh,
            y_out,
            w,
            h,
            &pl,
            false,
            op_i,
            inv_i,
            scale_row,
            scale_x_taps,
        );
        scale_blend_plane(
            su,
            suvw,
            suvh,
            u_out,
            uvw,
            uvh,
            &pl,
            true,
            op_i,
            inv_i,
            scale_row,
            scale_x_taps,
        );
        scale_blend_plane(
            sv,
            suvw,
            suvh,
            v_out,
            uvw,
            uvh,
            &pl,
            true,
            op_i,
            inv_i,
            scale_row,
            scale_x_taps,
        );
        return;
    }

    // BGRA / RGBA video or still image.
    let sw = src.width as usize;
    let sh = src.height as usize;
    let is_bgra = src.order == Order::Bgra;
    let (y_out, uv_rest) = out.split_at_mut(y_len);
    let (u_out, v_out) = uv_rest.split_at_mut(uv_len);

    // Fast 1:1 BGRA/RGBA -> BT.709 YUV420 path (1080p BT.601/untagged video and 1080p stills).
    let exact_rgb = sw == w
        && sh == h
        && is_identity_transform(transform)
        && crop.is_none()
        && src.pixels.len() >= w * h * 4;
    if exact_rgb {
        let Some(src_bytes) = src.pixels.get(..w * h * 4) else {
            return;
        };
        for (((src_pair, y_pair), u_row), v_row) in src_bytes
            .chunks_exact(w * 8)
            .zip(y_out.chunks_exact_mut(w * 2))
            .zip(u_out.chunks_exact_mut(uvw))
            .zip(v_out.chunks_exact_mut(uvw))
        {
            let (srow0, srow1) = src_pair.split_at(w * 4);
            let (yrow0, yrow1) = y_pair.split_at_mut(w);
            for (
                (
                    (
                        (
                            (
                                [s00, s01, s02, s03, s04, s05, s06, s07],
                                [s10, s11, s12, s13, s14, s15, s16, s17],
                            ),
                            [y00, y01],
                        ),
                        [y10, y11],
                    ),
                    u_slot,
                ),
                v_slot,
            ) in srow0
                .as_chunks::<8>()
                .0
                .iter()
                .zip(srow1.as_chunks::<8>().0.iter())
                .zip(yrow0.as_chunks_mut::<2>().0.iter_mut())
                .zip(yrow1.as_chunks_mut::<2>().0.iter_mut())
                .zip(u_row.iter_mut())
                .zip(v_row.iter_mut())
            {
                let px = [
                    [*s00, *s01, *s02, *s03],
                    [*s04, *s05, *s06, *s07],
                    [*s10, *s11, *s12, *s13],
                    [*s14, *s15, *s16, *s17],
                ];
                let mut sr = 0i32;
                let mut sg = 0i32;
                let mut sb = 0i32;
                let mut sa = 0i32;
                let dst_y = [y00, y01, y10, y11];
                for ([p0, p1, p2, p3], slot) in px.into_iter().zip(dst_y) {
                    let (r, g, b, a) = if is_bgra {
                        (i32::from(p2), i32::from(p1), i32::from(p0), i32::from(p3))
                    } else {
                        (i32::from(p0), i32::from(p1), i32::from(p2), i32::from(p3))
                    };
                    let eff_a = (a * op_i + 128) >> 8;
                    if eff_a >= 255 {
                        let yv = 16 + ((11966 * r + 40255 * g + 4064 * b + 32768) >> 16);
                        *slot = yv.clamp(0, 255) as u8;
                    } else if eff_a > 0 {
                        let yv = 16 + ((11966 * r + 40255 * g + 4064 * b + 32768) >> 16);
                        *slot = ((yv * eff_a + i32::from(*slot) * (255 - eff_a) + 127) / 255)
                            .clamp(0, 255) as u8;
                    }
                    sr += r;
                    sg += g;
                    sb += b;
                    sa += eff_a;
                }
                if sa > 0 {
                    let mr = sr >> 2;
                    let mg = sg >> 2;
                    let mb = sb >> 2;
                    let ma = sa >> 2;
                    let uv_u = 128 + ((-6596 * mr - 22191 * mg + 28787 * mb + 32768) >> 16);
                    let uv_v = 128 + ((28787 * mr - 26149 * mg - 2638 * mb + 32768) >> 16);
                    if ma >= 255 {
                        *u_slot = uv_u.clamp(0, 255) as u8;
                        *v_slot = uv_v.clamp(0, 255) as u8;
                    } else {
                        let inv = 255 - ma;
                        *u_slot = ((uv_u * ma + i32::from(*u_slot) * inv + 127) / 255).clamp(0, 255)
                            as u8;
                        *v_slot = ((uv_v * ma + i32::from(*v_slot) * inv + 127) / 255).clamp(0, 255)
                            as u8;
                    }
                }
            }
        }
        return;
    }

    // Separable 2-pass integer BGRA/RGBA scaling + BT.709 YUV420 conversion.
    // Replaces per-pixel float bilinear sampling with L1-resident vertical/horizontal
    // row passes and a branchless opaque 2x2 YUV420 interior loop (~10x faster on
    // scaled 720p/non-BT.709 footage and moving still images).
    if sw < 2 || sh == 0 || sw > u16::MAX as usize {
        return;
    }
    let Some(src_bytes) = src.pixels.get(..sw * sh * 4) else {
        return;
    };
    let dx0_bound = pl.dx0.min(w);
    let dx1_bound = pl.dx1.min(w);
    if dx1_bound <= dx0_bound {
        return;
    }
    scale_x_taps.clear();
    let max_x0 = sw - 2;
    let mut active_dx0 = dx1_bound;
    let mut active_dx1 = dx0_bound;
    for dx in dx0_bound..dx1_bound {
        let u = pl.u0 + ((dx as f32 + 0.5 - pl.left) * pl.inv_w) * pl.du;
        if !(0.0..=1.0).contains(&u) {
            continue;
        }
        if active_dx0 == dx1_bound {
            active_dx0 = dx;
        }
        active_dx1 = dx + 1;
        let fx = (u * sw as f32 - 0.5).clamp(0.0, (sw - 1) as f32);
        let raw_x0 = fx as usize;
        let (x0, wx) = if raw_x0 >= sw - 1 {
            (max_x0, 256u16)
        } else {
            (raw_x0, ((fx - raw_x0 as f32) * 256.0) as u16)
        };
        scale_x_taps.push((x0 as u16, wx));
    }
    if scale_x_taps.is_empty()
        || active_dx1 <= active_dx0
        || scale_x_taps.len() != active_dx1 - active_dx0
    {
        return;
    }

    let cdy0 = pl.dy0 / 2;
    let cdy1 = pl.dy1.div_ceil(2).min(uvh);
    let cdx0 = active_dx0 / 2;
    let cdx1 = active_dx1.div_ceil(2).min(uvw);
    let pair_dx0 = active_dx0.next_multiple_of(2).min(active_dx1);
    let pair_dx1 = ((active_dx1 / 2) * 2).max(pair_dx0);

    for cdy in cdy0..cdy1 {
        let dy0 = cdy * 2;
        let dy1 = dy0 + 1;
        let has0 = resample_rgba_row(
            src_bytes,
            sw,
            sh,
            is_bgra,
            &pl,
            dy0,
            h,
            scale_x_taps,
            scale_row,
            scale_rgba_row0,
        );
        let has1 = resample_rgba_row(
            src_bytes,
            sw,
            sh,
            is_bgra,
            &pl,
            dy1,
            h,
            scale_x_taps,
            scale_row,
            scale_rgba_row1,
        );
        if !has0 && !has1 {
            continue;
        }
        if has0 && has1 {
            // Optional odd left-edge column.
            if active_dx0 < pair_dx0 {
                blend_rgba_cell(
                    y_out,
                    u_out,
                    v_out,
                    w,
                    uvw,
                    active_dx0 / 2,
                    cdy,
                    active_dx0,
                    active_dx1,
                    Some(scale_rgba_row0.as_slice()),
                    Some(scale_rgba_row1.as_slice()),
                    op_i,
                );
            }
            // Hot aligned 2x2 interior loop (zero bounds checks, branchless opaque path).
            if pair_dx1 > pair_dx0 {
                let off0 = (pair_dx0 - active_dx0) * 4;
                let off1 = (pair_dx1 - active_dx0) * 4;
                let (Some(h0), Some(h1), Some(y_pair), Some(urow), Some(vrow)) = (
                    scale_rgba_row0.get(off0..off1),
                    scale_rgba_row1.get(off0..off1),
                    y_out.get_mut(dy0 * w..(dy1 + 1) * w),
                    u_out.get_mut(cdy * uvw + pair_dx0 / 2..cdy * uvw + pair_dx1 / 2),
                    v_out.get_mut(cdy * uvw + pair_dx0 / 2..cdy * uvw + pair_dx1 / 2),
                ) else {
                    continue;
                };
                let (yr0_full, yr1_full) = y_pair.split_at_mut(w);
                let (Some(yrow0), Some(yrow1)) = (
                    yr0_full.get_mut(pair_dx0..pair_dx1),
                    yr1_full.get_mut(pair_dx0..pair_dx1),
                ) else {
                    continue;
                };
                for (
                    (
                        (
                            (
                                (
                                    [r00, g00, b00, a00, r01, g01, b01, a01],
                                    [r10, g10, b10, a10, r11, g11, b11, a11],
                                ),
                                [y00, y01],
                            ),
                            [y10, y11],
                        ),
                        u_slot,
                    ),
                    v_slot,
                ) in h0
                    .as_chunks::<8>()
                    .0
                    .iter()
                    .zip(h1.as_chunks::<8>().0.iter())
                    .zip(yrow0.as_chunks_mut::<2>().0.iter_mut())
                    .zip(yrow1.as_chunks_mut::<2>().0.iter_mut())
                    .zip(urow.iter_mut())
                    .zip(vrow.iter_mut())
                {
                    if op_i >= 256 && (*a00 & *a01 & *a10 & *a11) == 255 {
                        let (ir00, ig00, ib00) =
                            (i32::from(*r00), i32::from(*g00), i32::from(*b00));
                        let (ir01, ig01, ib01) =
                            (i32::from(*r01), i32::from(*g01), i32::from(*b01));
                        let (ir10, ig10, ib10) =
                            (i32::from(*r10), i32::from(*g10), i32::from(*b10));
                        let (ir11, ig11, ib11) =
                            (i32::from(*r11), i32::from(*g11), i32::from(*b11));
                        *y00 = (16 + ((11966 * ir00 + 40255 * ig00 + 4064 * ib00 + 32768) >> 16))
                            as u8;
                        *y01 = (16 + ((11966 * ir01 + 40255 * ig01 + 4064 * ib01 + 32768) >> 16))
                            as u8;
                        *y10 = (16 + ((11966 * ir10 + 40255 * ig10 + 4064 * ib10 + 32768) >> 16))
                            as u8;
                        *y11 = (16 + ((11966 * ir11 + 40255 * ig11 + 4064 * ib11 + 32768) >> 16))
                            as u8;
                        let mr = (ir00 + ir01 + ir10 + ir11) >> 2;
                        let mg = (ig00 + ig01 + ig10 + ig11) >> 2;
                        let mb = (ib00 + ib01 + ib10 + ib11) >> 2;
                        *u_slot =
                            (128 + ((-6596 * mr - 22191 * mg + 28787 * mb + 32768) >> 16)) as u8;
                        *v_slot =
                            (128 + ((28787 * mr - 26149 * mg - 2638 * mb + 32768) >> 16)) as u8;
                    } else {
                        let px = [
                            (*r00, *g00, *b00, *a00),
                            (*r01, *g01, *b01, *a01),
                            (*r10, *g10, *b10, *a10),
                            (*r11, *g11, *b11, *a11),
                        ];
                        let (mut sr, mut sg, mut sb, mut sa) = (0i32, 0i32, 0i32, 0i32);
                        for ((ru, gu, bu, au), slot) in px.into_iter().zip([y00, y01, y10, y11]) {
                            let (r, g, b, a) =
                                (i32::from(ru), i32::from(gu), i32::from(bu), i32::from(au));
                            let eff_a = (a * op_i + 128) >> 8;
                            if eff_a >= 255 {
                                *slot = (16 + ((11966 * r + 40255 * g + 4064 * b + 32768) >> 16))
                                    .clamp(0, 255) as u8;
                            } else if eff_a > 0 {
                                let yv = 16 + ((11966 * r + 40255 * g + 4064 * b + 32768) >> 16);
                                *slot = ((yv * eff_a + i32::from(*slot) * (255 - eff_a) + 127)
                                    / 255)
                                    .clamp(0, 255) as u8;
                            }
                            sr += r;
                            sg += g;
                            sb += b;
                            sa += eff_a;
                        }
                        if sa > 0 {
                            let mr = sr >> 2;
                            let mg = sg >> 2;
                            let mb = sb >> 2;
                            let ma = sa >> 2;
                            let uv_u = 128 + ((-6596 * mr - 22191 * mg + 28787 * mb + 32768) >> 16);
                            let uv_v = 128 + ((28787 * mr - 26149 * mg - 2638 * mb + 32768) >> 16);
                            if ma >= 255 {
                                *u_slot = uv_u.clamp(0, 255) as u8;
                                *v_slot = uv_v.clamp(0, 255) as u8;
                            } else {
                                let inv = 255 - ma;
                                *u_slot = ((uv_u * ma + i32::from(*u_slot) * inv + 127) / 255)
                                    .clamp(0, 255) as u8;
                                *v_slot = ((uv_v * ma + i32::from(*v_slot) * inv + 127) / 255)
                                    .clamp(0, 255) as u8;
                            }
                        }
                    }
                }
            }
            // Optional even right-edge column.
            if pair_dx1 < active_dx1 {
                blend_rgba_cell(
                    y_out,
                    u_out,
                    v_out,
                    w,
                    uvw,
                    pair_dx1 / 2,
                    cdy,
                    active_dx0,
                    active_dx1,
                    Some(scale_rgba_row0.as_slice()),
                    Some(scale_rgba_row1.as_slice()),
                    op_i,
                );
            }
        } else {
            let r0_opt = has0.then_some(scale_rgba_row0.as_slice());
            let r1_opt = has1.then_some(scale_rgba_row1.as_slice());
            for cdx in cdx0..cdx1 {
                blend_rgba_cell(
                    y_out, u_out, v_out, w, uvw, cdx, cdy, active_dx0, active_dx1, r0_opt, r1_opt,
                    op_i,
                );
            }
        }
    }
}

/// Blends a stacked-alpha graphic (premultiplied top half over TV-range alpha bottom half)
/// directly in BT.709 YUV420 space — mathematically equivalent to premultiplied sRGB src_over.
fn blend_stacked_video(
    out: &mut [u8],
    w: usize,
    h: usize,
    src: &CpuFrame,
    transform: &Transform,
    opacity: f32,
    crop: &Crop,
) {
    let half_h = src.height / 2;
    if half_h < 2 {
        return;
    }
    let Some(pl) = compute_placement(w, h, src.width, half_h, transform, crop) else {
        return;
    };
    let y_len = w * h;
    let uvw = w / 2;
    let uvh = h / 2;
    let uv_len = uvw * uvh;
    let op_i = (opacity.clamp(0.0, 1.0) * 256.0).round() as i32;

    if src.order == Order::Yuv420 {
        let sw = src.width as usize;
        let sh = src.height as usize;
        let hh = half_h as usize;
        let sy_len = sw * sh;
        let suvw = sw / 2;
        let suvh = sh / 2;
        let shh_uv = hh / 2;
        let suv_len = suvw * suvh;
        let (Some(sy), Some(su), Some(sv)) = (
            src.pixels.get(..sy_len),
            src.pixels.get(sy_len..sy_len + suv_len),
            src.pixels.get(sy_len + suv_len..sy_len + 2 * suv_len),
        ) else {
            return;
        };
        let (Some(sy_top), Some(sy_bot)) = (sy.get(..sw * hh), sy.get(sw * hh..sw * 2 * hh)) else {
            return;
        };
        let (Some(su_top), Some(sv_top)) = (su.get(..suvw * shh_uv), sv.get(..suvw * shh_uv))
        else {
            return;
        };
        let (y_out, uv_rest) = out.split_at_mut(y_len);
        let (u_out, v_out) = uv_rest.split_at_mut(uv_len);

        let exact = sw == w && hh == h && is_identity_transform(transform) && crop.is_none();
        if exact {
            // Fast 1:1 stacked-alpha YUV420 blend with 32-pixel SIMD transparent-span skip.
            let alpha_lut = &tables().alpha_219;
            let (d_blks, d_rem) = y_out.as_chunks_mut::<32>();
            let (fg_blks, fg_rem) = sy_top.as_chunks::<32>();
            let (a_blks, a_rem) = sy_bot.as_chunks::<32>();
            for ((d_blk, fg_blk), a_blk) in d_blks.iter_mut().zip(fg_blks.iter()).zip(a_blks.iter())
            {
                if a_blk.iter().all(|&ya| ya <= 16) {
                    continue;
                }
                for (d, (&fg_y, &ya)) in d_blk.iter_mut().zip(fg_blk.iter().zip(a_blk.iter())) {
                    if ya <= 16 {
                        continue;
                    }
                    if ya >= 235 && op_i >= 256 {
                        *d = fg_y;
                        continue;
                    }
                    let a = lut256(alpha_lut, ya);
                    let eff_a = (a * op_i + 128) >> 8;
                    let fg_off = (i32::from(fg_y) - 16).max(0);
                    let bg_off = (i32::from(*d) - 16).max(0);
                    let res = 16 + (((fg_off * op_i) + bg_off * (256 - eff_a) + 128) >> 8);
                    *d = res.clamp(0, 255) as u8;
                }
            }
            for (d, (&fg_y, &ya)) in d_rem.iter_mut().zip(fg_rem.iter().zip(a_rem.iter())) {
                if ya <= 16 {
                    continue;
                }
                if ya >= 235 && op_i >= 256 {
                    *d = fg_y;
                    continue;
                }
                let a = lut256(alpha_lut, ya);
                let eff_a = (a * op_i + 128) >> 8;
                let fg_off = (i32::from(fg_y) - 16).max(0);
                let bg_off = (i32::from(*d) - 16).max(0);
                let res = 16 + (((fg_off * op_i) + bg_off * (256 - eff_a) + 128) >> 8);
                *d = res.clamp(0, 255) as u8;
            }
            for ((((a_pair, fg_u_row), fg_v_row), u_row), v_row) in sy_bot
                .chunks_exact(w * 2)
                .zip(su_top.chunks_exact(uvw))
                .zip(sv_top.chunks_exact(uvw))
                .zip(u_out.chunks_exact_mut(uvw))
                .zip(v_out.chunks_exact_mut(uvw))
            {
                if a_pair.iter().all(|&ya| ya <= 16) {
                    continue;
                }
                let (a_row0, a_row1) = a_pair.split_at(w);
                for ((((([a00, a01], [a10, a11]), &fg_u), &fg_v), u_slot), v_slot) in a_row0
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .zip(a_row1.as_chunks::<2>().0.iter())
                    .zip(fg_u_row.iter())
                    .zip(fg_v_row.iter())
                    .zip(u_row.iter_mut())
                    .zip(v_row.iter_mut())
                {
                    let ya =
                        (i32::from(*a00) + i32::from(*a01) + i32::from(*a10) + i32::from(*a11) + 2)
                            >> 2;
                    if ya <= 16 {
                        continue;
                    }
                    if ya >= 235 && op_i >= 256 {
                        *u_slot = fg_u;
                        *v_slot = fg_v;
                        continue;
                    }
                    let a = lut256(alpha_lut, ya.clamp(0, 255) as u8);
                    let eff_a = (a * op_i + 128) >> 8;
                    let inv = 256 - eff_a;
                    let res_u = 128
                        + (((i32::from(fg_u) - 128) * op_i
                            + (i32::from(*u_slot) - 128) * inv
                            + 128)
                            >> 8);
                    let res_v = 128
                        + (((i32::from(fg_v) - 128) * op_i
                            + (i32::from(*v_slot) - 128) * inv
                            + 128)
                            >> 8);
                    *u_slot = res_u.clamp(0, 255) as u8;
                    *v_slot = res_v.clamp(0, 255) as u8;
                }
            }
            return;
        }

        // Scaled / positioned stacked-alpha YUV420 layer.
        for dy in pl.dy0..pl.dy1 {
            let v = pl.v0 + ((dy as f32 + 0.5 - pl.top) * pl.inv_h) * pl.dv;
            if !(0.0..=1.0).contains(&v) {
                continue;
            }
            let fy = v * hh as f32 - 0.5;
            let row_off = dy * w;
            for dx in pl.dx0..pl.dx1 {
                let u = pl.u0 + ((dx as f32 + 0.5 - pl.left) * pl.inv_w) * pl.du;
                if !(0.0..=1.0).contains(&u) {
                    continue;
                }
                let fx = u * sw as f32 - 0.5;
                let ya = sample_plane_bilinear(sy_bot, sw, hh, fx, fy);
                if ya <= 16 {
                    continue;
                }
                let fg_y = sample_plane_bilinear(sy_top, sw, hh, fx, fy);
                if let Some(slot) = y_out.get_mut(row_off + dx) {
                    if ya >= 235 && op_i >= 256 {
                        *slot = fg_y.clamp(0, 255) as u8;
                    } else {
                        let a = ((ya - 16).clamp(0, 219) * 256 + 109) / 219;
                        let eff_a = (a * op_i + 128) >> 8;
                        let fg_off = (fg_y - 16).max(0);
                        let bg_off = (i32::from(*slot) - 16).max(0);
                        let res = 16 + (((fg_off * op_i) + bg_off * (256 - eff_a) + 128) >> 8);
                        *slot = res.clamp(0, 255) as u8;
                    }
                }
            }
        }
        let cdy0 = pl.dy0 / 2;
        let cdy1 = pl.dy1.div_ceil(2).min(uvh);
        let cdx0 = pl.dx0 / 2;
        let cdx1 = pl.dx1.div_ceil(2).min(uvw);
        for cdy in cdy0..cdy1 {
            let v = pl.v0 + ((cdy as f32 * 2.0 + 1.0 - pl.top) * pl.inv_h) * pl.dv;
            if !(0.0..=1.0).contains(&v) {
                continue;
            }
            let fy_uv = v * shh_uv as f32 - 0.5;
            let fy_a = v * hh as f32 - 0.5;
            let row_off = cdy * uvw;
            for cdx in cdx0..cdx1 {
                let u = pl.u0 + ((cdx as f32 * 2.0 + 1.0 - pl.left) * pl.inv_w) * pl.du;
                if !(0.0..=1.0).contains(&u) {
                    continue;
                }
                let fx_a = u * sw as f32 - 0.5;
                let ya = sample_plane_bilinear(sy_bot, sw, hh, fx_a, fy_a);
                if ya <= 16 {
                    continue;
                }
                let fx_uv = u * suvw as f32 - 0.5;
                let fg_u = sample_plane_bilinear(su_top, suvw, shh_uv, fx_uv, fy_uv);
                let fg_v = sample_plane_bilinear(sv_top, suvw, shh_uv, fx_uv, fy_uv);
                let a = ((ya - 16).clamp(0, 219) * 256 + 109) / 219;
                let eff_a = (a * op_i + 128) >> 8;
                let inv = 256 - eff_a;
                let uvi = row_off + cdx;
                if let Some(slot) = u_out.get_mut(uvi) {
                    let res =
                        128 + (((fg_u - 128) * op_i + (i32::from(*slot) - 128) * inv + 128) >> 8);
                    *slot = res.clamp(0, 255) as u8;
                }
                if let Some(slot) = v_out.get_mut(uvi) {
                    let res =
                        128 + (((fg_v - 128) * op_i + (i32::from(*slot) - 128) * inv + 128) >> 8);
                    *slot = res.clamp(0, 255) as u8;
                }
            }
        }
        return;
    }

    // BGRA / RGBA stacked-alpha fallback (e.g. scaled-down source).
    let sw = src.width as usize;
    let hh = half_h as usize;
    let is_bgra = src.order == Order::Bgra;
    let half_bytes = sw * hh * 4;
    let (Some(top_px), Some(bot_px)) = (
        src.pixels.get(..half_bytes),
        src.pixels.get(half_bytes..half_bytes * 2),
    ) else {
        return;
    };
    let (y_out, uv_rest) = out.split_at_mut(y_len);
    let (u_out, v_out) = uv_rest.split_at_mut(uv_len);
    let cdy0 = pl.dy0 / 2;
    let cdy1 = pl.dy1.div_ceil(2).min(uvh);
    let cdx0 = pl.dx0 / 2;
    let cdx1 = pl.dx1.div_ceil(2).min(uvw);
    for cdy in cdy0..cdy1 {
        let dy0 = cdy * 2;
        let dy1 = dy0 + 1;
        for cdx in cdx0..cdx1 {
            let dx0 = cdx * 2;
            let dx1 = dx0 + 1;
            let (mut sr, mut sg, mut sb, mut sa, mut cnt) = (0i32, 0i32, 0i32, 0i32, 0i32);
            for dy in [dy0, dy1] {
                if dy < pl.dy0 || dy >= pl.dy1 {
                    continue;
                }
                let v = pl.v0 + ((dy as f32 + 0.5 - pl.top) * pl.inv_h) * pl.dv;
                if !(0.0..=1.0).contains(&v) {
                    continue;
                }
                let sy = ((v * hh as f32).floor() as usize).min(hh.saturating_sub(1));
                for dx in [dx0, dx1] {
                    if dx < pl.dx0 || dx >= pl.dx1 {
                        continue;
                    }
                    let u = pl.u0 + ((dx as f32 + 0.5 - pl.left) * pl.inv_w) * pl.du;
                    if !(0.0..=1.0).contains(&u) {
                        continue;
                    }
                    let sx = ((u * sw as f32).floor() as usize).min(sw.saturating_sub(1));
                    let i = (sy * sw + sx) * 4;
                    let a_val = i32::from(bot_px.get(i + 1).copied().unwrap_or(0));
                    if a_val == 0 {
                        continue;
                    }
                    let c = top_px.get(i..i + 4).unwrap_or(&[0, 0, 0, 0]);
                    let (c0, c1, c2) = (
                        i32::from(c.first().copied().unwrap_or(0)),
                        i32::from(c.get(1).copied().unwrap_or(0)),
                        i32::from(c.get(2).copied().unwrap_or(0)),
                    );
                    let (r, g, b) = if is_bgra {
                        (c2.min(a_val), c1.min(a_val), c0.min(a_val))
                    } else {
                        (c0.min(a_val), c1.min(a_val), c2.min(a_val))
                    };
                    let (yo, _, _) = premult_rgb_to_yuv_off(r, g, b);
                    let eff_a = (a_val * op_i + 128) >> 8;
                    if let Some(slot) = y_out.get_mut(dy * w + dx) {
                        let bg = (i32::from(*slot) - 16).max(0);
                        let res = 16 + (((i32::from(yo) * op_i + bg * (255 - eff_a)) + 127) / 255);
                        *slot = res.clamp(0, 255) as u8;
                    }
                    sr += r;
                    sg += g;
                    sb += b;
                    sa += eff_a;
                    cnt += 1;
                }
            }
            if cnt > 0 && sa > 0 {
                let (_, uo, vo) = premult_rgb_to_yuv_off(sr / cnt, sg / cnt, sb / cnt);
                let eff_a = sa / cnt;
                let inv = 255 - eff_a;
                let uvi = cdy * uvw + cdx;
                if let Some(slot) = u_out.get_mut(uvi) {
                    let bg = i32::from(*slot) - 128;
                    *slot =
                        (128 + ((i32::from(uo) * op_i + bg * inv + 127) / 255)).clamp(0, 255) as u8;
                }
                if let Some(slot) = v_out.get_mut(uvi) {
                    let bg = i32::from(*slot) - 128;
                    *slot =
                        (128 + ((i32::from(vo) * op_i + bg * inv + 127) / 255)).clamp(0, 255) as u8;
                }
            }
        }
    }
}

fn blend_sprite(out: &mut [u8], w: usize, h: usize, sprite: &TextSprite, opacity: f32) {
    if sprite.w == 0 || sprite.h == 0 || opacity <= 0.0 {
        return;
    }
    let op_i = (opacity.clamp(0.0, 1.0) * 256.0).round() as i32;
    let full_op = op_i >= 256;
    let y_len = w * h;
    let uvw = w / 2;
    let uv_len = uvw * (h / 2);
    let (y_out, uv_rest) = out.split_at_mut(y_len);
    let (u_out, v_out) = uv_rest.split_at_mut(uv_len);

    for row in 0..sprite.h {
        let dst_off = (sprite.y0 + row) * w + sprite.x0;
        let src_off = row * sprite.w;
        let (Some(dst_row), Some(sy_row), Some(sa_row)) = (
            y_out.get_mut(dst_off..dst_off + sprite.w),
            sprite.y_off.get(src_off..src_off + sprite.w),
            sprite.alpha.get(src_off..src_off + sprite.w),
        ) else {
            continue;
        };
        if full_op {
            for (d, (&yo, &a)) in dst_row.iter_mut().zip(sy_row.iter().zip(sa_row.iter())) {
                if a == 0 {
                    continue;
                }
                if a == 255 {
                    *d = (16 + i32::from(yo)).clamp(0, 255) as u8;
                } else {
                    let bg = (i32::from(*d) - 16).max(0);
                    let inv = 255 - i32::from(a);
                    *d = (16 + i32::from(yo) + ((bg * inv + 127) / 255)).clamp(0, 255) as u8;
                }
            }
        } else {
            for (d, (&yo, &a)) in dst_row.iter_mut().zip(sy_row.iter().zip(sa_row.iter())) {
                if a == 0 {
                    continue;
                }
                let eff_a = (i32::from(a) * op_i + 128) >> 8;
                let eff_yo = (i32::from(yo) * op_i + 128) >> 8;
                let bg = (i32::from(*d) - 16).max(0);
                let inv = 255 - eff_a;
                *d = (16 + eff_yo + ((bg * inv + 127) / 255)).clamp(0, 255) as u8;
            }
        }
    }

    let suvw = sprite.w / 2;
    let suvh = sprite.h / 2;
    let cx0 = sprite.x0 / 2;
    let cy0 = sprite.y0 / 2;
    for row in 0..suvh {
        let dst_off = (cy0 + row) * uvw + cx0;
        let src_off = row * suvw;
        let (Some(du_row), Some(dv_row), Some(su_row), Some(sv_row), Some(sa_row)) = (
            u_out.get_mut(dst_off..dst_off + suvw),
            v_out.get_mut(dst_off..dst_off + suvw),
            sprite.u_off.get(src_off..src_off + suvw),
            sprite.v_off.get(src_off..src_off + suvw),
            sprite.uv_alpha.get(src_off..src_off + suvw),
        ) else {
            continue;
        };
        for ((((&a, &uo), &vo), du), dv) in sa_row
            .iter()
            .zip(su_row.iter())
            .zip(sv_row.iter())
            .zip(du_row.iter_mut())
            .zip(dv_row.iter_mut())
        {
            if a == 0 {
                continue;
            }
            let uo = i32::from(uo);
            let vo = i32::from(vo);
            if full_op && a == 255 {
                *du = (128 + uo).clamp(0, 255) as u8;
                *dv = (128 + vo).clamp(0, 255) as u8;
            } else {
                let eff_a = if full_op {
                    i32::from(a)
                } else {
                    (i32::from(a) * op_i + 128) >> 8
                };
                let eff_uo = if full_op { uo } else { (uo * op_i + 128) >> 8 };
                let eff_vo = if full_op { vo } else { (vo * op_i + 128) >> 8 };
                let inv = 255 - eff_a;
                let bg_u = i32::from(*du) - 128;
                let bg_v = i32::from(*dv) - 128;
                *du = (128 + eff_uo + ((bg_u * inv + 127) / 255)).clamp(0, 255) as u8;
                *dv = (128 + eff_vo + ((bg_v * inv + 127) / 255)).clamp(0, 255) as u8;
            }
        }
    }
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0).max(1e-6)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[allow(clippy::too_many_arguments)]
fn blur_plane(
    plane: &mut [u8],
    pw: usize,
    ph: usize,
    blur: &Blur,
    opacity: f32,
    scale: f32,
    src_copy: &mut Vec<u8>,
    tmp_a: &mut Vec<f32>,
    tmp_b: &mut Vec<f32>,
) {
    let cx = pw as f32 * 0.5 + blur.x * scale;
    let cy = ph as f32 * 0.5 + blur.y * scale;
    let hw = blur.width * scale * 0.5;
    let hh = blur.height * scale * 0.5;
    let whole = hw <= 0.0 || hh <= 0.0;
    let feather = blur.feather.max(1.0) * scale;
    let x0 = if whole {
        0
    } else {
        (cx - hw - feather).floor().clamp(0.0, pw as f32) as usize
    };
    let y0 = if whole {
        0
    } else {
        (cy - hh - feather).floor().clamp(0.0, ph as f32) as usize
    };
    let x1 = if whole {
        pw
    } else {
        (cx + hw + feather).ceil().clamp(0.0, pw as f32) as usize
    };
    let y1 = if whole {
        ph
    } else {
        (cy + hh + feather).ceil().clamp(0.0, ph as f32) as usize
    };
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let rect = blur.shape == BlurShape::Rect;
    let corner = 0.2 * hw.min(hh);
    let edge_distance = |x: usize, y: usize| -> f32 {
        let dx = (x as f32 + 0.5 - cx).abs();
        let dy = (y as f32 + 0.5 - cy).abs();
        if rect {
            let ax = dx - hw + corner;
            let ay = dy - hh + corner;
            let outside = ax.max(0.0).hypot(ay.max(0.0));
            outside + ax.max(ay).min(0.0) - corner
        } else {
            let hx = hw.max(0.5);
            let hy = hh.max(0.5);
            let k0 = (dx / hx).hypot(dy / hy);
            let k1 = (dx / (hx * hx)).hypot(dy / (hy * hy));
            if k1 < 1e-6 {
                -hx.min(hy)
            } else {
                k0 * (k0 - 1.0) / k1
            }
        }
    };
    let cover_at = |x: usize, y: usize| -> f32 {
        if whole {
            return opacity;
        }
        let d = edge_distance(x, y);
        opacity * (1.0 - smoothstep(0.0, feather, d))
    };

    // Border-inward 16-ring harmonic smooth fill (exact match to `region_blur.wgsl` smooth fill).
    if blur.style == BlurStyle::Smooth && !whole {
        let full_h = ph as f32 / scale;
        let sigma = (full_h / 540.0 * 3.0).clamp(2.0, 8.0) * scale;
        let pad = (sigma * 1.5).max(4.0 * scale);
        let eps = (hw.min(hh) * 0.12).max(4.0 * scale);
        let eps2 = eps * eps;
        let sample_rad = (sigma * 1.5).round().clamp(1.0, 12.0) as isize;
        let mut ring_x = [0.0f32; 16];
        let mut ring_y = [0.0f32; 16];
        let mut ring_v = [0.0f32; 16];
        for i in 0..16 {
            let ang = i as f32 * (std::f32::consts::TAU / 16.0);
            let (dir_x, dir_y) = (ang.cos(), ang.sin());
            let (hx, hy) = (hw.max(1.0) + pad, hh.max(1.0) + pad);
            let (rx, ry) = if rect {
                let s = (hx / dir_x.abs().max(1e-4)).min(hy / dir_y.abs().max(1e-4));
                (dir_x * s, dir_y * s)
            } else {
                (dir_x * hx, dir_y * hy)
            };
            let px = (cx + rx).clamp(1.0, (pw.saturating_sub(1)) as f32);
            let py = (cy + ry).clamp(1.0, (ph.saturating_sub(1)) as f32);
            // Local Gaussian-weighted pre-blur around the clean outer ring sample point.
            let ix = px.round() as isize;
            let iy = py.round() as isize;
            let mut sum = 0.0f32;
            let mut wsum = 0.0f32;
            let inv_2s2 = 0.5 / (sigma * sigma).max(0.25);
            for oy in -sample_rad..=sample_rad {
                let sy = (iy + oy).clamp(0, ph.saturating_sub(1) as isize) as usize;
                let wy = (-(oy * oy) as f32 * inv_2s2).exp();
                let row_off = sy * pw;
                for ox in -sample_rad..=sample_rad {
                    let sx = (ix + ox).clamp(0, pw.saturating_sub(1) as isize) as usize;
                    let w = wy * (-(ox * ox) as f32 * inv_2s2).exp();
                    sum += f32::from(plane.get(row_off + sx).copied().unwrap_or(0)) * w;
                    wsum += w;
                }
            }
            if let (Some(rx_s), Some(ry_s), Some(rv_s)) =
                (ring_x.get_mut(i), ring_y.get_mut(i), ring_v.get_mut(i))
            {
                *rx_s = px;
                *ry_s = py;
                *rv_s = if wsum > 0.0 { sum / wsum } else { 0.0 };
            }
        }
        // Evaluate the smooth harmonic fill on a coarse grid (`step = 4` on large regions)
        // and bilinearly upsample: harmonic surfaces are smooth so 16x fewer inverse-distance
        // evaluations preserve <0.2/255 accuracy while cutting CPU time by ~12x.
        let bw = x1 - x0;
        let bh = y1 - y0;
        let step: usize = if bw >= 48 && bh >= 48 {
            4
        } else if bw >= 16 && bh >= 16 {
            2
        } else {
            1
        };
        let gw = bw.div_ceil(step) + 1;
        let gh = bh.div_ceil(step) + 1;
        tmp_a.resize(gw * gh, 0.0);
        for gy in 0..gh {
            let fy = (y0 + (gy * step).min(bh.saturating_sub(1))) as f32 + 0.5;
            let row = gy * gw;
            for gx in 0..gw {
                let fx = (x0 + (gx * step).min(bw.saturating_sub(1))) as f32 + 0.5;
                let mut sum = 0.0f32;
                let mut wsum = 0.0f32;
                for ((&rx, &ry), &rv) in ring_x.iter().zip(ring_y.iter()).zip(ring_v.iter()) {
                    let dx = rx - fx;
                    let dy = ry - fy;
                    let w = 1.0 / (dx * dx + dy * dy + eps2);
                    sum += rv * w;
                    wsum += w;
                }
                if let Some(slot) = tmp_a.get_mut(row + gx) {
                    *slot = sum / wsum.max(1e-6);
                }
            }
        }
        let inv_step = 1.0 / step as f32;
        let inner_hx = (hw - feather).max(0.0);
        let inner_hy = (hh - feather).max(0.0);
        for y in y0..y1 {
            let dy_abs = (y as f32 + 0.5 - cy).abs();
            let ly = (y - y0) as f32 * inv_step;
            let gy0 = (ly as usize).min(gh.saturating_sub(1));
            let gy1 = (gy0 + 1).min(gh.saturating_sub(1));
            let wy = ly - gy0 as f32;
            let row_off = y * pw;
            let (Some(dst_row), Some(gr0), Some(gr1)) = (
                plane.get_mut(row_off + x0..row_off + x1),
                tmp_a.get(gy0 * gw..(gy0 + 1) * gw),
                tmp_a.get(gy1 * gw..(gy1 + 1) * gw),
            ) else {
                continue;
            };
            for (offset, slot) in dst_row.iter_mut().enumerate() {
                let x = x0 + offset;
                let dx_abs = (x as f32 + 0.5 - cx).abs();
                let cover = if rect && dx_abs < inner_hx && dy_abs < inner_hy {
                    opacity
                } else {
                    let d = edge_distance(x, y);
                    if d >= feather {
                        continue;
                    }
                    if d <= 0.0 {
                        opacity
                    } else {
                        let t = (d / feather).clamp(0.0, 1.0);
                        let c = 0.5 + 0.5 * (std::f32::consts::PI * t).cos();
                        opacity * c * c.sqrt()
                    }
                };
                if cover <= 0.0 {
                    continue;
                }
                let lx = offset as f32 * inv_step;
                let gx0 = (lx as usize).min(gw.saturating_sub(1));
                let gx1 = (gx0 + 1).min(gw.saturating_sub(1));
                let wx = lx - gx0 as f32;
                let p00 = gr0.get(gx0).copied().unwrap_or(0.0);
                let p10 = gr0.get(gx1).copied().unwrap_or(0.0);
                let p01 = gr1.get(gx0).copied().unwrap_or(0.0);
                let p11 = gr1.get(gx1).copied().unwrap_or(0.0);
                let fill =
                    (p00 * (1.0 - wx) + p10 * wx) * (1.0 - wy) + (p01 * (1.0 - wx) + p11 * wx) * wy;
                let base = f32::from(*slot);
                *slot = (base + (fill - base) * cover).round().clamp(0.0, 255.0) as u8;
            }
        }
        return;
    }

    if blur.mosaic > 0.0 {
        let block = (blur.mosaic * scale).max(1.0);
        src_copy.resize(plane.len(), 0);
        src_copy.copy_from_slice(plane);
        for y in y0..y1 {
            let sy = (((y as f32 / block).floor() + 0.5) * block)
                .clamp(0.0, ph.saturating_sub(1) as f32) as usize;
            let row_off = y * pw;
            let src_row = sy * pw;
            for x in x0..x1 {
                let c = cover_at(x, y);
                if c <= 0.0 {
                    continue;
                }
                let sx = (((x as f32 / block).floor() + 0.5) * block)
                    .clamp(0.0, pw.saturating_sub(1) as f32) as usize;
                let s = f32::from(src_copy.get(src_row + sx).copied().unwrap_or(0));
                if let Some(slot) = plane.get_mut(row_off + x) {
                    let b = f32::from(*slot);
                    *slot = (b + (s - b) * c).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
        return;
    }

    let sigma = (blur.radius * scale).max(0.5);
    let q: usize = if whole && sigma >= 28.0 {
        8
    } else if sigma >= 14.0 {
        4
    } else if sigma >= 6.0 {
        2
    } else {
        1
    };
    let sig = ((sigma * sigma - 0.25 * (q * q - 1) as f32).max(0.01)).sqrt() / q as f32;
    let n = (3.0 * sig).ceil().clamp(1.0, 48.0) as usize;
    let pad = q * (n + 1);
    let sx0 = x0 as isize - pad as isize;
    let sy0 = y0 as isize - pad as isize;
    let rw = (x1 - x0 + 2 * pad).div_ceil(q);
    let rh = (y1 - y0 + 2 * pad).div_ceil(q);
    if rw == 0 || rh == 0 {
        return;
    }

    tmp_a.resize(rw * rh, 0.0);
    tmp_b.resize(rw * rh, 0.0);
    let inv_q2 = 1.0 / (q * q) as f32;
    for ry in 0..rh {
        let row_dst = ry * rw;
        for rx in 0..rw {
            let mut sum = 0u32;
            for j in 0..q {
                let py =
                    (sy0 + (ry * q + j) as isize).clamp(0, ph.saturating_sub(1) as isize) as usize;
                let row_off = py * pw;
                for i in 0..q {
                    let px = (sx0 + (rx * q + i) as isize).clamp(0, pw.saturating_sub(1) as isize)
                        as usize;
                    sum += u32::from(plane.get(row_off + px).copied().unwrap_or(0));
                }
            }
            if let Some(slot) = tmp_a.get_mut(row_dst + rx) {
                *slot = sum as f32 * inv_q2;
            }
        }
    }
    // O(1)-per-pixel 3-pass sliding-window box blur approximating Gaussian(sig).
    let w_ideal = ((12.0 * sig * sig / 3.0) + 1.0).sqrt();
    let mut wl = w_ideal.floor() as usize;
    if wl.is_multiple_of(2) {
        wl = wl.saturating_sub(1);
    }
    wl = wl.max(1);
    let wu = wl + 2;
    let m_ideal =
        (12.0 * sig * sig - (3 * wl * wl + 12 * wl + 9) as f32) / (-4.0 * wl as f32 - 4.0);
    let m = m_ideal.round().clamp(0.0, 3.0) as usize;
    let radii = [
        (if 0 < m { wl } else { wu }) / 2,
        (if 1 < m { wl } else { wu }) / 2,
        (if 2 < m { wl } else { wu }) / 2,
    ];
    for r in radii {
        if r == 0 {
            continue;
        }
        box_blur_h(tmp_a, tmp_b, rw, rh, r);
        box_blur_v(tmp_b, tmp_a, rw, rh, r);
    }

    // Convert small blurred grid (`rw * rh`) to u8 once, then upsample in pure integer math.
    src_copy.clear();
    src_copy.reserve(rw * rh);
    for &v in tmp_a.iter().take(rw * rh) {
        src_copy.push(v.round().clamp(0.0, 255.0) as u8);
    }
    let last_x = rw.saturating_sub(1);
    let last_y = rh.saturating_sub(1);
    let max_x0 = rw.saturating_sub(2);
    let x_taps: Vec<(u16, u16)> = (x0..x1)
        .map(|x| {
            let fx = ((x as f32 - sx0 as f32 + 0.5) / q as f32 - 0.5).clamp(0.0, last_x as f32);
            let rx0 = fx as usize;
            if rw < 2 {
                (0u16, 0u16)
            } else if rx0 >= last_x {
                (max_x0.min(u16::MAX as usize) as u16, 256u16)
            } else {
                (
                    rx0.min(u16::MAX as usize) as u16,
                    ((fx - rx0 as f32) * 256.0) as u16,
                )
            }
        })
        .collect();
    let op_i = (opacity.clamp(0.0, 1.0) * 256.0).round() as i32;
    let inv_i = 256 - op_i;
    let mut row_tmp = vec![0u8; rw];
    for y in y0..y1 {
        let fy = ((y as f32 - sy0 as f32 + 0.5) / q as f32 - 0.5).clamp(0.0, last_y as f32);
        let ry0 = fy as usize;
        let ry1 = (ry0 + 1).min(last_y);
        let wy = ((fy - ry0 as f32) * 256.0) as i32;
        let inv_wy = 256 - wy;
        let row_off = y * pw;
        let (Some(dst_row), Some(r0), Some(r1)) = (
            plane.get_mut(row_off + x0..row_off + x1),
            src_copy.get(ry0 * rw..(ry0 + 1) * rw),
            src_copy.get(ry1 * rw..(ry1 + 1) * rw),
        ) else {
            continue;
        };
        let src_line: &[u8] = if ry0 == ry1 || wy == 0 {
            r0
        } else if wy >= 256 {
            r1
        } else {
            for ((out_b, &a), &b) in row_tmp.iter_mut().zip(r0.iter()).zip(r1.iter()) {
                *out_b = ((i32::from(a) * inv_wy + i32::from(b) * wy + 128) >> 8) as u8;
            }
            &row_tmp
        };
        if whole && rw >= 2 {
            scale_row_horiz(src_line, dst_row, &x_taps, op_i, inv_i);
        } else {
            for (offset, (slot, &(rx0_u16, wx_u16))) in
                dst_row.iter_mut().zip(x_taps.iter()).enumerate()
            {
                let c = if whole {
                    opacity
                } else {
                    cover_at(x0 + offset, y)
                };
                if c <= 0.0 {
                    continue;
                }
                let rx0 = usize::from(rx0_u16);
                let rx1 = (rx0 + 1).min(last_x);
                let wx = i32::from(wx_u16);
                let p0 = i32::from(src_line.get(rx0).copied().unwrap_or(0));
                let p1 = i32::from(src_line.get(rx1).copied().unwrap_or(0));
                let blurred = (p0 * (256 - wx) + p1 * wx + 128) >> 8;
                let ci = (c * 256.0).round() as i32;
                *slot =
                    ((blurred * ci + i32::from(*slot) * (256 - ci) + 128) >> 8).clamp(0, 255) as u8;
            }
        }
    }
}

/// O(1)-per-pixel horizontal running-sum box blur (`src` -> `dst`).
#[allow(clippy::indexing_slicing)]
fn box_blur_h(src: &[f32], dst: &mut [f32], rw: usize, rh: usize, r: usize) {
    if rw == 0 || rh == 0 || src.len() < rw * rh || dst.len() < rw * rh {
        return;
    }
    let inv = 1.0 / (2 * r + 1) as f32;
    let last = rw - 1;
    for y in 0..rh {
        let s = &src[y * rw..(y + 1) * rw];
        let d = &mut dst[y * rw..(y + 1) * rw];
        let fv = s[0];
        let lv = s[last];
        let mut acc = fv * (r + 1) as f32;
        for j in 0..r {
            acc += s[j.min(last)];
        }
        for x in 0..rw {
            let right = if x + r <= last { s[x + r] } else { lv };
            let left = if x > r { s[x - r - 1] } else { fv };
            if x > 0 {
                acc += right - left;
            } else {
                acc += right - fv;
            }
            d[x] = acc * inv;
        }
    }
}

/// O(1)-per-pixel vertical running-sum box blur (`src` -> `dst`).
#[allow(clippy::indexing_slicing)]
fn box_blur_v(src: &[f32], dst: &mut [f32], rw: usize, rh: usize, r: usize) {
    if rw == 0 || rh == 0 || src.len() < rw * rh || dst.len() < rw * rh {
        return;
    }
    let inv = 1.0 / (2 * r + 1) as f32;
    let last = rh - 1;
    for x in 0..rw {
        let fv = src[x];
        let lv = src[last * rw + x];
        let mut acc = fv * (r + 1) as f32;
        for j in 0..r {
            acc += src[j.min(last) * rw + x];
        }
        for y in 0..rh {
            let bot = if y + r <= last {
                src[(y + r) * rw + x]
            } else {
                lv
            };
            let top = if y > r { src[(y - r - 1) * rw + x] } else { fv };
            if y > 0 {
                acc += bot - top;
            } else {
                acc += bot - fv;
            }
            dst[y * rw + x] = acc * inv;
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use edit_core::{TextAnimation, TextStyle};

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
                Order::Yuv420 => {
                    r.upload_video_yuv420(id, frame.width, frame.height, &frame.pixels)
                }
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
        rx.recv().unwrap().unwrap();
        let view = buf.slice(..).get_mapped_range().unwrap();
        let out = view.to_vec();
        drop(view);
        buf.unmap();
        out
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
        assert!(can_compose(&scene, &clips, w, h, false));
        let mut cpu = CpuCompositor::new(w, h);
        let mut cpu_out = Vec::new();
        cpu.compose(&scene, &clips, &mut cpu_out).unwrap();
        let gpu_out = gpu_render_yuv420(&scene, &clips);
        let y_len = (w * h) as usize;
        let mae_y: f64 = cpu_out[..y_len]
            .iter()
            .zip(&gpu_out[..y_len])
            .map(|(&a, &b)| f64::from(a.abs_diff(b)))
            .sum::<f64>()
            / y_len as f64;
        let mae_uv: f64 = cpu_out[y_len..]
            .iter()
            .zip(&gpu_out[y_len..])
            .map(|(&a, &b)| f64::from(a.abs_diff(b)))
            .sum::<f64>()
            / (cpu_out.len() - y_len) as f64;
        assert!(mae_y < 1.5, "luma MAE too high: {mae_y:.3}");
        assert!(mae_uv < 1.5, "chroma MAE too high: {mae_uv:.3}");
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
        assert!(can_compose(&scene, &clips, w, h, false));
        let mut cpu = CpuCompositor::new(w, h);
        let mut cpu_out = Vec::new();
        cpu.compose(&scene, &clips, &mut cpu_out).unwrap();
        let gpu_out = gpu_render_yuv420(&scene, &clips);
        let y_len = uw * uh;
        let mae_y: f64 = cpu_out[..y_len]
            .iter()
            .zip(&gpu_out[..y_len])
            .map(|(&a, &b)| f64::from(a.abs_diff(b)))
            .sum::<f64>()
            / y_len as f64;
        let mae_uv: f64 = cpu_out[y_len..]
            .iter()
            .zip(&gpu_out[y_len..])
            .map(|(&a, &b)| f64::from(a.abs_diff(b)))
            .sum::<f64>()
            / (cpu_out.len() - y_len) as f64;
        assert!(mae_y < 1.5, "stacked luma MAE too high: {mae_y:.3}");
        assert!(mae_uv < 1.5, "stacked chroma MAE too high: {mae_uv:.3}");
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
        assert!(can_compose(&scene, &clips, w, h, false));
        let mut cpu = CpuCompositor::new(w, h);
        let mut cpu_out = Vec::new();
        cpu.compose(&scene, &clips, &mut cpu_out).unwrap();
        let gpu_out = gpu_render_yuv420(&scene, &clips);
        let y_len = (w * h) as usize;
        let mae_y: f64 = cpu_out[..y_len]
            .iter()
            .zip(&gpu_out[..y_len])
            .map(|(&a, &b)| f64::from(a.abs_diff(b)))
            .sum::<f64>()
            / y_len as f64;
        let mae_uv: f64 = cpu_out[y_len..]
            .iter()
            .zip(&gpu_out[y_len..])
            .map(|(&a, &b)| f64::from(a.abs_diff(b)))
            .sum::<f64>()
            / (cpu_out.len() - y_len) as f64;
        assert!(
            mae_y < 1.5,
            "scaled+smooth+fade luma MAE too high: {mae_y:.3}"
        );
        assert!(
            mae_uv < 1.5,
            "scaled+smooth+fade chroma MAE too high: {mae_uv:.3}"
        );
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
        assert!(can_compose(&scene, &clips, w, h, false));
        let mut cpu = CpuCompositor::new(w, h);
        let mut cpu_out = Vec::new();
        cpu.compose(&scene, &clips, &mut cpu_out).unwrap();
        let gpu_out = gpu_render_yuv420(&scene, &clips);
        let y_len = (w * h) as usize;
        let mae_y: f64 = cpu_out[..y_len]
            .iter()
            .zip(&gpu_out[..y_len])
            .map(|(&a, &b)| f64::from(a.abs_diff(b)))
            .sum::<f64>()
            / y_len as f64;
        let mae_uv: f64 = cpu_out[y_len..]
            .iter()
            .zip(&gpu_out[y_len..])
            .map(|(&a, &b)| f64::from(a.abs_diff(b)))
            .sum::<f64>()
            / (cpu_out.len() - y_len) as f64;
        assert!(
            mae_y < 1.5,
            "scaled BGRA/RGBA luma MAE too high: {mae_y:.3}"
        );
        assert!(
            mae_uv < 1.5,
            "scaled BGRA/RGBA chroma MAE too high: {mae_uv:.3}"
        );
    }
}
