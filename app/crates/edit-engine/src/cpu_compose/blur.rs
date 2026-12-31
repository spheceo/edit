//! Feathered privacy masks on each output plane. Scratch rows are reused
//! across frames, with chroma distances measured at half resolution.
use super::{horizontal::Horizontal, smoothstep, CpuCompositor};
use edit_core::{Blur, BlurShape, BlurStyle};

impl CpuCompositor {
    pub(super) fn apply_blur(&mut self, out: &mut [u8], blur: &Blur, opacity: f32) {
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

    // Use the 16 clean outer samples of region_blur.wgsl for a smooth fill.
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
            let px = (cx + rx).clamp(1.0, (pw.max(2) - 1) as f32);
            let py = (cy + ry).clamp(1.0, (ph.max(2) - 1) as f32);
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
    let last_y = rh.saturating_sub(1);
    let mut horizontal = Horizontal::default();
    horizontal.prepare::<1>(
        rw,
        (x0..x1).map(|x| (x as f32 - sx0 as f32 + 0.5) / (q * rw) as f32),
        false,
    );
    let op_i = (opacity.clamp(0.0, 1.0) * 256.0).round() as i32;
    let mut masked_row = if whole {
        Vec::new()
    } else {
        vec![0u8; x1 - x0]
    };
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
        if whole {
            horizontal.row::<1>(src_line, dst_row, op_i);
        } else {
            horizontal.row::<1>(src_line, &mut masked_row, 256);
            for (offset, (slot, &blurred)) in dst_row.iter_mut().zip(&masked_row).enumerate() {
                let ci = (cover_at(x0 + offset, y) * 256.0).round() as i32;
                *slot = ((i32::from(blurred) * ci + i32::from(*slot) * (256 - ci) + 128) >> 8)
                    .clamp(0, 255) as u8;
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
