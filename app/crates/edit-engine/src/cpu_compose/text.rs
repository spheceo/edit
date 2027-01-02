//! Draw each text state through the shared renderer, including opacity,
//! and cache just its non-transparent rectangle for the next frame.
use super::*;
use std::hash::{Hash, Hasher};

// A long caption can occupy the entire screen. A count alone could keep
// half a GiB of full-frame titles per lane. Count four 1080p canvases,
// or one larger title, while still limiting tiny captions to 64 entries.
const MAX_PIXELS: usize = 4 * 1920 * 1080;
const MAX_SPRITES: usize = 64;

impl CpuCompositor {
    pub(super) fn insert_sprite(&mut self, key: u64, sprite: TextSprite) {
        let mut pixels =
            self.sprites.values().map(|s| s.w * s.h).sum::<usize>() + sprite.w * sprite.h;
        while self.sprites.len() >= MAX_SPRITES || pixels > MAX_PIXELS {
            let Some((&oldest, old)) = self.sprites.iter().min_by_key(|(_, s)| s.last_used) else {
                break;
            };
            pixels -= old.w * old.h;
            self.sprites.remove(&oldest);
        }
        self.sprites.insert(key, sprite);
    }

    pub(super) fn rasterize_text(&mut self, layer: &Layer) -> Result<TextSprite, String> {
        let (w, h) = (self.width, self.height);
        let renderer = match self.text_renderer.as_mut() {
            Some(r) => r,
            None => {
                let mut r = crate::render::new_renderer(w, h)?;
                r.set_see_through(true);
                self.text_renderer.insert(r)
            }
        };
        let ([x, y, width, height], px) = renderer.render_sprite(&Scene {
            width: w,
            height: h,
            layers: vec![layer.clone()],
        })?;
        let (uw, uh) = (width as usize, height as usize);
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
                last_used: self.clock,
                ..Default::default()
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
            x0: x as usize + l,
            y0: y as usize + t,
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
}
pub(super) fn text_cache_key(layer: &Layer) -> u64 {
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
        let settled = edit_render::text_settled_at(animation, text, style);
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

pub(super) fn blend_sprite(out: &mut [u8], w: usize, h: usize, sprite: &TextSprite) {
    if sprite.w == 0 || sprite.h == 0 {
        return;
    }
    let (y, uv) = out.split_at_mut(w * h);
    let (u, v) = uv.split_at_mut(w * h / 4);
    let blend = |plane: &mut [u8], offsets: &[i16], alpha: &[u8], divisor: usize, black: i32| {
        let stride = w / divisor;
        let wide = sprite.w / divisor;
        let origin = sprite.y0 / divisor * stride + sprite.x0 / divisor;
        for (row, (fg, coverage)) in offsets
            .chunks_exact(wide)
            .zip(alpha.chunks_exact(wide))
            .enumerate()
        {
            let start = origin + row * stride;
            let Some(line) = plane.get_mut(start..start + wide) else {
                continue;
            };
            for ((dst, &offset), &a) in line.iter_mut().zip(fg).zip(coverage) {
                if a == 0 {
                    continue;
                }
                let a = i32::from(a);
                let bg = (i32::from(*dst) * (255 - a) + black * a + 127) / 255;
                *dst = (bg + i32::from(offset)).clamp(0, 255) as u8;
            }
        }
    };
    blend(y, &sprite.y_off, &sprite.alpha, 1, 16);
    blend(u, &sprite.u_off, &sprite.uv_alpha, 2, 128);
    blend(v, &sprite.v_off, &sprite.uv_alpha, 2, 128);
}
