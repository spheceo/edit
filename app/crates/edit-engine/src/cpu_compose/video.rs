//! Scaled footage, stills and stacked-alpha graphics share the same crop
//! and project-pixel coordinates as the renderer.
use super::horizontal::Horizontal;
use super::*;
use edit_core::Crop;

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
    // A quad covers the pixels whose centres lie inside its edges.
    let dx0 = (left - 0.5).ceil().clamp(0.0, cw) as usize;
    let dy0 = (top - 0.5).ceil().clamp(0.0, ch) as usize;
    let dx1 = (left + quad_w - 0.5).ceil().clamp(0.0, cw) as usize;
    let dy1 = (top + quad_h - 0.5).ceil().clamp(0.0, ch) as usize;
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
pub(super) fn sample_plane_bilinear(plane: &[u8], sw: usize, sh: usize, fx: f32, fy: f32) -> i32 {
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

/// A single separable scaler per lane. Vertical interpolation is a
/// sequential pass. Horizontal offsets and weights are reused down the frame.
#[derive(Default)]
pub(super) struct Scaling {
    horizontal: Horizontal,
    vertical: Vec<u8>,
    rows: [Vec<u8>; 2],
}

impl Placement {
    fn u(&self, x: f32) -> f32 {
        self.u0 + ((x - self.left) * self.inv_w) * self.du
    }

    fn v(&self, y: f32) -> f32 {
        self.v0 + ((y - self.top) * self.inv_h) * self.dv
    }
}

fn vertical_row<'a>(
    src: &'a [u8],
    stride: usize,
    v: f32,
    scratch: &'a mut Vec<u8>,
) -> Option<&'a [u8]> {
    let height = src.len().checked_div(stride)?;
    let last = height.checked_sub(1)?;
    let y = (v * height as f32 - 0.5).clamp(0.0, last as f32);
    let top = y as usize;
    let weight = ((y - top as f32) * 256.0) as i32;
    let a = src.get(top * stride..(top + 1) * stride)?;
    if top == last || weight == 0 {
        return Some(a);
    }
    let b = src.get((top + 1) * stride..(top + 2) * stride)?;
    scratch.resize(stride, 0);
    for ((dst, &p), &q) in scratch.iter_mut().zip(a).zip(b) {
        *dst = ((i32::from(p) * (256 - weight) + i32::from(q) * weight + 128) >> 8) as u8;
    }
    Some(scratch.as_slice())
}

impl Scaling {
    fn plane(
        &mut self,
        src: &[u8],
        dst: &mut [u8],
        widths: (usize, usize),
        pl: &Placement,
        chroma: bool,
        opacity: i32,
    ) {
        let (sw, dw) = widths;
        let step = if chroma { 2 } else { 1 };
        let centre = |i: usize| (i as f32 + 0.5) * step as f32;
        let x0 = pl.dx0 / step;
        let x1 = pl.dx1.div_ceil(step);
        let y0 = pl.dy0 / step;
        let y1 = pl.dy1.div_ceil(step);
        self.horizontal
            .prepare::<1>(sw, (x0..x1).map(|x| pl.u(centre(x))), false);
        for (y, dest) in dst.chunks_exact_mut(dw).enumerate().take(y1).skip(y0) {
            let (Some(row), Some(out)) = (
                vertical_row(src, sw, pl.v(centre(y)), &mut self.vertical),
                dest.get_mut(x0..x1),
            ) else {
                continue;
            };
            self.horizontal.row::<1>(row, out, opacity);
        }
    }

    // Include both rows and columns of the 2x2 chroma cell at the edge.
    // Pad uncovered pixels with transparent black before blending.
    fn rgb_pair(&mut self, src: &[u8], sw: usize, pl: &Placement, y: usize) {
        let pad_left = (pl.dx0 % 2) * 4;
        let len = (pl.dx1 - pl.dx0) * 4;
        for (dy, dest) in (y..).zip(&mut self.rows) {
            dest.resize((pad_left + len).next_multiple_of(8), 0);
            if dy < pl.dy0 || dy >= pl.dy1 {
                dest.fill(0);
                continue;
            }
            let v = pl.v(dy as f32 + 0.5);
            let Some(row) = vertical_row(src, sw * 4, v, &mut self.vertical) else {
                dest.fill(0);
                continue;
            };
            let (left, rest) = dest.split_at_mut(pad_left);
            let (out, right) = rest.split_at_mut(len);
            left.fill(0);
            right.fill(0);
            self.horizontal.row::<4>(row, out, 256);
        }
    }
}

/// Convert one pair of rows to BT.709. Most footage is fully opaque. On
/// edges, weight each pixel's colour by its coverage before subsampling UV,
/// so hidden RGB in transparent pixels cannot leak into their neighbours.
#[inline]
pub(super) fn blend_rgb_rows<const BGRA: bool>(
    rows: [&[u8]; 2],
    luma: [&mut [u8]; 2],
    u: &mut [u8],
    v: &mut [u8],
    opacity: i32,
) {
    let [first, second] = luma;
    #[cfg(target_arch = "x86_64")]
    let done = if opacity == 256 && std::is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 is present. The conversion only takes whole blocks
        // from the supplied slices and stops before any translucent pixel.
        unsafe { avx2::opaque_rows::<BGRA>(rows, [first, second], u, v) }
    } else {
        0
    };
    #[cfg(not(target_arch = "x86_64"))]
    let done = 0;
    let [top, bottom] = rows.map(|row| row.as_chunks::<4>().0.as_chunks::<2>().0);
    let [yt, yb] = [first, second].map(|row| row.as_chunks_mut::<2>().0);
    let cells = top
        .iter()
        .zip(bottom)
        .zip(yt.iter_mut().zip(yb))
        .zip(u.iter_mut().zip(v))
        .skip(done / 2);
    for (((&[a, b], &[c, d]), ([y0, y1], [y2, y3])), (u, v)) in cells {
        let pixels = [a, b, c, d].map(|[r, g, b, a]| {
            let (r, b) = if BGRA { (b, r) } else { (r, b) };
            [i32::from(r), i32::from(g), i32::from(b), i32::from(a)]
        });
        let mut red = 0;
        let mut green = 0;
        let mut blue = 0;
        if opacity == 256 && a[3] & b[3] & c[3] & d[3] == 255 {
            for ([r, g, b, _], y) in pixels.into_iter().zip([y0, y1, y2, y3]) {
                *y = rgb_to_yuv709(r, g, b).0;
                red += r;
                green += g;
                blue += b;
            }
            (_, *u, *v) = rgb_to_yuv709((red + 2) >> 2, (green + 2) >> 2, (blue + 2) >> 2);
            continue;
        }
        let mut coverage = 0;
        for ([r, g, b, a], y) in pixels.into_iter().zip([y0, y1, y2, y3]) {
            let alpha = (a * opacity + 128) >> 8;
            let fg = i32::from(rgb_to_yuv709(r, g, b).0);
            *y = ((fg * alpha + i32::from(*y) * (255 - alpha) + 127) / 255) as u8;
            red += r * alpha;
            green += g * alpha;
            blue += b * alpha;
            coverage += alpha;
        }
        if coverage > 0 {
            let premult = |sum| (sum + 510) / 1020;
            let (_, cb, cr) = premult_rgb_to_yuv_off(premult(red), premult(green), premult(blue));
            for (dst, offset) in [(u, cb), (v, cr)] {
                let bg = (i32::from(*dst) * (1020 - coverage) + 128 * coverage + 510) / 1020;
                *dst = (bg + i32::from(offset)).clamp(0, 255) as u8;
            }
        }
    }
}

pub(super) fn blend_video(
    out: &mut [u8],
    (w, h): (usize, usize),
    src: &CpuFrame,
    transform: &Transform,
    opacity: f32,
    crop: &Crop,
    scaling: &mut Scaling,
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
    let (sw, sh) = (src.width as usize, src.height as usize);
    let exact = sw == w && sh == h && is_identity_transform(transform) && crop.is_none();
    if src.order == Order::Yuv420 {
        let Some(planes) = src.native_planes(src.width, src.height) else {
            return;
        };
        if exact {
            if op_i >= 256 {
                out.copy_from_slice(planes);
            } else {
                let inv = 256 - op_i;
                for (d, &s) in out.iter_mut().zip(planes) {
                    *d = ((i32::from(s) * op_i + i32::from(*d) * inv + 128) >> 8) as u8;
                }
            }
            return;
        }
        let (sy, uv) = planes.split_at(sw * sh);
        let (su, sv) = uv.split_at(sw * sh / 4);
        let (y_out, uv_rest) = out.split_at_mut(y_len);
        let (u_out, v_out) = uv_rest.split_at_mut(uv_len);
        scaling.plane(sy, y_out, (sw, w), &pl, false, op_i);
        for (source, target) in [(su, u_out), (sv, v_out)] {
            scaling.plane(source, target, (sw / 2, uvw), &pl, true, op_i);
        }
        return;
    }

    // BGRA / RGBA video or still image.
    let is_bgra = src.order == Order::Bgra;
    let (y_out, uv_rest) = out.split_at_mut(y_len);
    let (u_out, v_out) = uv_rest.split_at_mut(uv_len);

    // Fast 1:1 BGRA/RGBA -> BT.709 YUV420 path (1080p BT.601/untagged video and 1080p stills).
    let Some(src_bytes) = src.pixels.get(..sw * sh * 4) else {
        return;
    };
    if exact {
        for (((src_pair, y_pair), u_row), v_row) in src_bytes
            .chunks_exact(w * 8)
            .zip(y_out.chunks_exact_mut(w * 2))
            .zip(u_out.chunks_exact_mut(uvw))
            .zip(v_out.chunks_exact_mut(uvw))
        {
            let (srow0, srow1) = src_pair.split_at(w * 4);
            let (yrow0, yrow1) = y_pair.split_at_mut(w);
            if is_bgra {
                blend_rgb_rows::<true>([srow0, srow1], [yrow0, yrow1], u_row, v_row, op_i);
            } else {
                blend_rgb_rows::<false>([srow0, srow1], [yrow0, yrow1], u_row, v_row, op_i);
            }
        }
        return;
    }

    scaling
        .horizontal
        .prepare::<4>(sw, (pl.dx0..pl.dx1).map(|x| pl.u(x as f32 + 0.5)), is_bgra);
    let x0 = pl.dx0 / 2 * 2;
    let x1 = pl.dx1.next_multiple_of(2);
    for cy in pl.dy0 / 2..pl.dy1.div_ceil(2).min(uvh) {
        let dy = cy * 2;
        scaling.rgb_pair(src_bytes, sw, &pl, dy);
        let (prev, next) = y_out.split_at_mut((dy + 1) * w);
        let uv_range = cy * uvw + x0 / 2..cy * uvw + x1 / 2;
        if let (Some(y0), Some(y1), Some(u), Some(v)) = (
            prev.get_mut(dy * w + x0..dy * w + x1),
            next.get_mut(x0..x1),
            u_out.get_mut(uv_range.clone()),
            v_out.get_mut(uv_range),
        ) {
            blend_rgb_rows::<false>(
                scaling.rows.each_ref().map(Vec::as_slice),
                [y0, y1],
                u,
                v,
                op_i,
            );
        }
    }
}

/// Blends a stacked-alpha graphic (premultiplied top half over TV-range alpha bottom half)
/// directly in BT.709 YUV420 space — mathematically equivalent to premultiplied sRGB src_over.
pub(super) fn blend_stacked_video(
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
            let blend = |dst: &mut u8, fg_y: u8, ya: u8| {
                if ya <= 16 {
                    return;
                }
                if ya >= 235 && op_i >= 256 {
                    *dst = fg_y;
                    return;
                }
                let a = lut256(alpha_lut, ya);
                let eff_a = (a * op_i + 128) >> 8;
                let fg_off = (i32::from(fg_y) - 16).max(0);
                let bg_off = (i32::from(*dst) - 16).max(0);
                let res = 16 + (((fg_off * op_i) + bg_off * (256 - eff_a) + 128) >> 8);
                *dst = res.clamp(0, 255) as u8;
            };
            let (blocks, tail) = y_out.as_chunks_mut::<32>();
            let (fg, fg_tail) = sy_top.as_chunks::<32>();
            let (alpha, alpha_tail) = sy_bot.as_chunks::<32>();
            for ((dst, fg), alpha) in blocks.iter_mut().zip(fg).zip(alpha) {
                if alpha.iter().all(|&ya| ya <= 16) {
                    continue;
                }
                for ((d, &fg_y), &ya) in dst.iter_mut().zip(fg).zip(alpha) {
                    blend(d, fg_y, ya);
                }
            }
            for ((d, &fg_y), &ya) in tail.iter_mut().zip(fg_tail).zip(alpha_tail) {
                blend(d, fg_y, ya);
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
