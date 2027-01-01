// The same Edit glyph rasterizer, colour and layout. Blend the lifted box, shadow,
// two glow radii and premultiplied letter image into a small CPU sprite.
use edit_core::Layer;
use edit_render::text::{rasterize, FontBook, GlyphCache, LabelSpec, TextSpec};
pub struct Type {
    pub(super) book: FontBook,
    pub(super) cache: GlyphCache,
}
fn rgba(dest: &mut [f32; 4], p: [f32; 4], a: f32) {
    let alpha = (p[3] * a).clamp(0., 1.);
    for k in 0..3 {
        dest[k] = dest[k] * (1. - alpha) + p[k] * alpha;
    }
    dest[3] += alpha * (1. - dest[3]);
}
fn erf(x: f32) -> f32 {
    let a = x.abs();
    let d = 1. + (0.278393 + (0.230389 + 0.078108 * a * a) * a) * a;
    x.signum() * (1. - 1. / (d * d * d * d))
}
fn covered(at: f32, half: f32, sigma: f32) -> f32 {
    let k = 1. / (std::f32::consts::SQRT_2 * sigma);
    (erf((at + half) * k) - erf((at - half) * k)) * 0.5
}
fn blurred(alpha: &[f32], w: usize, h: usize, sigma: f32) -> Vec<f32> {
    let taps = (2. * sigma).ceil().clamp(1., 48.) as i32;
    let rad = (sigma * 3.).ceil() as usize + 1;
    let mut kernel = vec![0.; rad * 2 + 1];
    let mut sum = 0.;
    for t in -taps..=taps {
        let x = t as f32 * 3. * sigma / taps as f32;
        let value = (-0.5 * x * x / (sigma * sigma)).exp();
        sum += value;
        let base = x.floor();
        let frac = x - base;
        let ix = (rad as i32 + base as i32) as usize;
        kernel[ix] += value * (1. - frac);
        kernel[ix + 1] += value * frac;
    }
    for a in &mut kernel {
        *a /= sum;
    }
    let mut tmp = vec![0.0f32; w * h];
    for (src, dest) in alpha.chunks_exact(w).zip(tmp.chunks_exact_mut(w)) {
        if src.iter().all(|p| *p == 0.) {
            continue;
        }
        for (i, &scale) in kernel.iter().enumerate() {
            if scale <= 0. {
                continue;
            }
            let shift = i.abs_diff(rad);
            if shift >= w {
                continue;
            }
            let (a, b) = if i >= rad {
                (&src[shift..], &mut dest[..w - shift])
            } else {
                (&src[..w - shift], &mut dest[shift..])
            };
            for (v, d) in a.iter().zip(b) {
                *d += v * scale;
            }
        }
    }
    for v in &mut tmp {
        *v = (*v * 255.).round() / 255.;
    }
    let mut out = vec![0.0f32; w * h];
    for (i, &scale) in kernel.iter().enumerate() {
        if scale <= 0. {
            continue;
        }
        let shift = i.abs_diff(rad) * w;
        if shift >= out.len() {
            continue;
        }
        let n = out.len() - shift;
        let (a, b) = if i >= rad {
            (&tmp[shift..], &mut out[..n])
        } else {
            (&tmp[..n], &mut out[shift..])
        };
        for (v, d) in a.iter().zip(b) {
            *d += v * scale;
        }
    }
    for v in &mut out {
        *v = (*v * 255.).round() / 255.;
    }
    out
}
fn coord(q: f32, n: usize) -> (usize, usize, f32) {
    let a = q.clamp(0., (n - 1) as f32);
    let i = a as usize;
    (i, (i + 1).min(n - 1), a - i as f32)
}
fn sample(v: &[f32], w: usize, h: usize, x: f32, y: f32) -> f32 {
    if x < -0.5 || y < -0.5 || x >= w as f32 - 0.5 || y >= h as f32 - 0.5 {
        return 0.;
    }
    let (a, b, u) = coord(x, w);
    let (c, d, t) = coord(y, h);
    let lo = v[c * w + a] * (1. - u) + v[c * w + b] * u;
    let hi = v[d * w + a] * (1. - u) + v[d * w + b] * u;
    lo + (hi - lo) * t
}
impl Type {
    pub fn new() -> Self {
        let mut book = FontBook::default();
        book.reset_to_bundled().unwrap();
        Self {
            book,
            cache: GlyphCache::default(),
        }
    }
    pub fn draw(
        &mut self,
        layer: &Layer,
        moving: bool,
    ) -> Result<(Vec<u8>, usize, usize, usize, usize, f32, f32), [usize; 2]> {
        let Layer::Text {
            text,
            style: s,
            transform,
            animation,
            local_frame,
            shown_glyphs,
            opacity,
            ..
        } = layer
        else {
            unreachable!()
        };
        let scale = transform.scale;
        assert_eq!(transform.rotation, 0.);
        assert!(s.leader.is_none());
        let px = s.size * scale;
        let glow = if s.glow.enabled {
            s.glow.radius.max(0.) * scale
        } else {
            0.
        };
        let reach = s
            .shadow
            .map_or(0., |a| (a.distance + a.size + a.blur * 1.5) * scale);
        let pad = 2. * glow + reach + px * 0.5 + 2.;
        let spec = TextSpec {
            text,
            align: s.align,
            family: &s.font,
            weight: s.weight,
            px,
            color: s.color,
            tracking: s.tracking * scale,
            line_height: s.line_height,
            animation,
            local_frame: *local_frame,
            shown_glyphs: *shown_glyphs,
            pad,
            max_width: s.max_width.map(|v| v * scale),
            label: s.label.as_ref().map(|label| {
                let ratio = label.size / s.size.max(1.);
                let above = s
                    .background
                    .map_or(label.size * 0.3, |b| b.pad_y * (1. + ratio));
                LabelSpec {
                    text: &label.text,
                    px: label.size * scale,
                    color: label.color,
                    above: above * scale,
                }
            }),
        };
        let img = rasterize(&self.book, &mut self.cache, &spec).unwrap();
        let (w, h) = (img.width as usize, img.height as usize);
        let width = (w + 11) & !3;
        let height = (h + 11) & !3;
        // Leave the full transform to Edit if a title exceeds the viewport.
        if width > 1920 || height > 1080 {
            return Err([width, height]);
        }
        let mut dst = vec![[0.0f32; 4]; width * height];
        // Keep the rasterizer's samples on their own grid. A glyph with an
        // odd extent would otherwise be resampled twice during a shake.
        let x_shift = if moving { (w % 2) as f32 * 0.5 } else { 0. };
        let y_shift = if moving { (h % 2) as f32 * 0.5 } else { 0. };
        let half_width = width as f32 * 0.5 - x_shift;
        let half_height = height as f32 * 0.5 - y_shift;
        let op = *opacity;
        let [dx, dy, bw, bh] = img.shown_box;
        if let Some(b) = s.background.filter(|_| bw > 0. && bh > 0.) {
            assert_eq!(b.border, 0.);
            let hx = bw * 0.5 + b.pad_x * scale;
            let hy = bh * 0.5 + b.pad_y * scale;
            if let Some(sh) = s.shadow {
                let sigma = (2. * sh.blur * scale / (std::f32::consts::TAU).sqrt()).max(0.01);
                let a = sh.angle.to_radians();
                let tx = dx + sh.distance * scale * a.sin();
                let ty = dy - sh.distance * scale * a.cos();
                let wx: Vec<_> = (0..width)
                    .map(|x| {
                        covered(
                            x as f32 + 0.5 - half_width - tx,
                            hx + sh.size * scale,
                            sigma,
                        )
                    })
                    .collect();
                for (y, row) in dst.chunks_exact_mut(width).enumerate() {
                    let wy = covered(
                        y as f32 + 0.5 - half_height - ty,
                        hy + sh.size * scale,
                        sigma,
                    ) * op
                        * sh.opacity;
                    for (d, x) in row.iter_mut().zip(&wx) {
                        rgba(d, sh.color.0, wy * x);
                    }
                }
            }
            let mut paint = |dx: f32, dy: f32, hx: f32, hy: f32| {
                let left = ((half_width + dx - hx - 0.5).ceil() as usize).min(width);
                let right = ((half_width + dx + hx - 0.5).ceil() as usize).min(width);
                let from = ((half_height + dy - hy - 0.5).ceil() as usize).min(height);
                let to = ((half_height + dy + hy - 0.5).ceil() as usize).min(height);
                for y in from..to {
                    for d in &mut dst[y * width + left..y * width + right] {
                        rgba(d, b.color.0, b.opacity * op)
                    }
                }
            };
            paint(dx, dy, hx, hy);
            if let (Some([ww, hh, above]), Some(label)) = (img.label, s.label.as_ref()) {
                let ratio = label.size / s.size.max(1.);
                paint(
                    0.,
                    -above,
                    ww * 0.5 + b.pad_x * scale * ratio,
                    hh * 0.5 + b.pad_y * scale * ratio,
                );
            }
        }
        let alpha = img
            .pixels
            .chunks_exact(4)
            .map(|p| p[3] as f32 / 255.)
            .collect::<Vec<_>>();
        let x0 = (width - w) as f32 * 0.5 - x_shift;
        let y0 = (height - h) as f32 * 0.5 - y_shift;
        let mut draw = |sigma: f32, shade: bool, dx: f32, dy: f32, col: [f32; 4], strength: f32| {
            let v = blurred(&alpha, w, h, sigma);
            for y in 0..height {
                for x in 0..width {
                    let a = sample(&v, w, h, x as f32 - x0 - dx, y as f32 - y0 - dy);
                    if a > 0. {
                        rgba(
                            &mut dst[y * width + x],
                            col,
                            if shade { (a * 2.5).min(1.) } else { a } * strength * op,
                        );
                    }
                }
            }
        };
        if let Some(sh) = s.shadow {
            let angle = sh.angle.to_radians();
            draw(
                ((sh.blur + sh.size) * 0.5 * scale).max(0.5),
                true,
                sh.distance * scale * angle.sin(),
                -sh.distance * scale * angle.cos(),
                sh.color.0,
                sh.opacity,
            );
        }
        if glow > 0. && s.glow.strength > 0. {
            for sigma in [glow * 0.5, glow * 0.25] {
                draw(
                    sigma,
                    false,
                    0.,
                    0.,
                    s.glow.color.unwrap_or(s.color).0,
                    s.glow.strength,
                );
            }
        }
        let mut lo = width;
        let mut hi = 0;
        let mut top = height;
        let mut bottom = 0;
        let mut packed = vec![0u8; width * height * 4];
        for y in 0..height {
            let yy = y as f32 - y0;
            let (t, b, v) = coord(yy, h);
            for x in 0..width {
                let xx = x as f32 - x0;
                let i = y * width + x;
                let mut p = dst[i];
                if xx >= -0.5 && yy >= -0.5 && xx < w as f32 - 0.5 && yy < h as f32 - 0.5 {
                    let (l, r, u) = coord(xx, w);
                    let get = |k: usize| {
                        let row = |j: usize| {
                            img.pixels[(j * w + l) * 4 + k] as f32 * (1. - u)
                                + img.pixels[(j * w + r) * 4 + k] as f32 * u
                        };
                        (row(t) * (1. - v) + row(b) * v) * (op / 255.)
                    };
                    let inv = 1. - get(3);
                    for (k, c) in p.iter_mut().enumerate() {
                        *c = *c * inv + get(k);
                    }
                }
                for (k, c) in p.iter().enumerate() {
                    packed[i * 4 + k] = (c.clamp(0., 1.) * 255.).round() as u8;
                }
                if packed[4 * i + 3] > 0 {
                    lo = lo.min(x);
                    hi = hi.max(x + 1);
                    top = top.min(y);
                    bottom = bottom.max(y + 1);
                }
            }
        }
        if hi == 0 {
            return Ok((vec![], 0, 0, 0, 0, 0., 0.));
        }
        lo &= !1;
        top &= !1;
        hi = (hi + 1) & !1;
        bottom = (bottom + 1) & !1;
        let mut out = Vec::with_capacity(4 * (hi - lo) * (bottom - top));
        for y in top..bottom {
            out.extend_from_slice(&packed[(y * width + lo) * 4..(y * width + hi) * 4]);
        }
        Ok((
            out,
            960 - width / 2 + lo,
            540 - height / 2 + top,
            hi - lo,
            bottom - top,
            x_shift,
            y_shift,
        ))
    }
}
