//! Colour grading in the same order and units as adjust.wgsl. Curves are
//! shared across a shot and falloff is recalculated only when the shape moves.
use super::*;

impl CpuCompositor {
    pub(super) fn apply_grade(&mut self, out: &mut [u8], g: &Grade, opacity: f32) {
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
                let denom = half_diag * g.vignette_size.max(0.01);
                let vig_aspect = g.vignette_aspect.max(0.05);
                // The model uses pixels. The shader measures both axes in frame heights.
                let cx = g.vignette_x / self.height as f32;
                let cy = g.vignette_y / self.height as f32;
                let inv_w = 1.0 / self.width as f32;
                let inv_h = 1.0 / self.height as f32;
                for (y, row) in self.vignette_falloff.chunks_exact_mut(w).enumerate() {
                    let uv_y = (y as f32 + 0.5) * inv_h;
                    let dy = (uv_y - 0.5) - cy;
                    let dy2 = dy * dy;
                    for (x, slot) in row.iter_mut().enumerate() {
                        let uv_x = (x as f32 + 0.5) * inv_w;
                        let dx = ((uv_x - 0.5) * aspect - cx) / vig_aspect;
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
        // The shader desaturates toward BT.709 luma, then darkens, then
        // mixes with the original. When that cannot clip, scale the Y and
        // UV offsets separately and skip the trip through RGB.
        if (-1.0..=0.0).contains(&g.saturation)
            && (0.0..=1.0).contains(&g.vignette)
            && g.exposure == 0.0
            && g.contrast == 0.0
            && g.temperature == 0.0
            && g.focus_exposure == 0.0
            && g.vignette_saturation == 0.0
            && g.fade == 0.0
        {
            let (y_plane, uv_rest) = out.split_at_mut(y_len);
            let chroma = ((1.0 + op * g.saturation) * 4096.0).round() as i32;
            let scale_uv =
                |byte: u8, gain: i32| (128 + (((i32::from(byte) - 128) * gain + 2048) >> 12)) as u8;
            if !has_vignette {
                for byte in uv_rest {
                    *byte = scale_uv(*byte, chroma);
                }
                return;
            }
            let vig_op_q12 = (g.vignette * op * 4096.0).round() as i32;
            let chroma_vig = (g.vignette * op * (1.0 + g.saturation) * 4096.0).round() as i32;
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
                    let gain = (chroma - ((chroma_vig * f + 2048) >> 12)).clamp(0, 4096);
                    *u_slot = scale_uv(*u_slot, gain);
                    *v_slot = scale_uv(*v_slot, gain);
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

        let Some(default_lut) = curves.luts.first() else {
            return;
        };
        let image = (w, h);
        if folded {
            // The channel curves include the whole adjustment.
            map_rgb(out, image, &[], |rgb, _| lookup(default_lut, rgb));
            return;
        }

        let base_sat = ((1.0 + g.saturation) * 1024.0).round() as i32;
        let vig_sat = (g.vignette_saturation * 1024.0).round() as i32;
        let vig = (g.vignette * 4096.0).round() as i32;
        let fade = (g.fade.clamp(0.0, 1.0) * 1024.0).round() as i32;
        let opacity = (op * 1024.0).round() as i32;
        let falloff = if has_vignette {
            self.vignette_falloff.as_slice()
        } else {
            &[]
        };
        if !has_focus && g.fade <= 0.0 && op == 1.0 && g.vignette_saturation == 0.0 {
            // A single curve and a fixed saturation, including vignette over a tint.
            map_rgb(out, image, falloff, |rgb, f| {
                let color = saturate(lookup(default_lut, rgb), base_sat.max(0));
                let gain = 4096 - ((vig * f + 2048) >> 12);
                color.map(|value| ((value * gain + 2048) >> 12).clamp(0, 4096))
            });
            return;
        }

        map_rgb(out, image, falloff, |rgb, f| {
            let curve = if has_focus {
                let bucket = ((f * 31 + 2048) >> 12).clamp(0, 31) as usize;
                curves.luts.get(bucket).unwrap_or(default_lut)
            } else {
                default_lut
            };
            let saturation = (base_sat + ((vig_sat * f + 2048) >> 12)).max(0);
            let mut color = saturate(lookup(curve, rgb), saturation);
            let gain = 4096 - ((vig * f + 2048) >> 12);
            for (channel, input) in color.iter_mut().zip(rgb) {
                let mut value = (*channel * gain + 2048) >> 12;
                if fade > 0 {
                    let faded = (0.07 * 4096.0) as i32 + ((value * 840 + 512) >> 10);
                    value += ((faded - value) * fade + 512) >> 10;
                }
                value = value.max(0);
                if opacity < 1024 {
                    let base = (i32::from(input) * 4096 + 127) / 255;
                    value = base + (((value - base) * opacity + 512) >> 10);
                }
                *channel = value.clamp(0, 4096);
            }
            color
        });
    }
}

#[inline]
fn lookup([red, green, blue]: &[[i32; 256]; 3], [r, g, b]: [u8; 3]) -> [i32; 3] {
    [lut256(red, r), lut256(green, g), lut256(blue, b)]
}

#[inline]
fn saturate([r, g, b]: [i32; 3], saturation: i32) -> [i32; 3] {
    if saturation == 1024 {
        return [r, g, b];
    }
    let luma = (218 * r + 732 * g + 74 * b + 512) >> 10;
    [r, g, b].map(|channel| luma + (((channel - luma) * saturation + 512) >> 10))
}

/// Grade four luma pixels at a time. They share one source chroma sample
/// and their mean RGB after grading produces the new chroma. The closure
/// selects the per-pixel work once per frame, keeping a simple tint cheap.
#[inline(always)]
fn map_rgb(
    out: &mut [u8],
    (w, h): (usize, usize),
    falloff: &[u16],
    grade: impl Fn([u8; 3], i32) -> [i32; 3],
) {
    let tbl = tables();
    let (luma, uv) = out.split_at_mut(w * h);
    let (u, v) = uv.split_at_mut(w * h / 4);
    let mut mask_rows = falloff.chunks_exact(w * 2);
    for ((pair, u_row), v_row) in luma
        .chunks_exact_mut(w * 2)
        .zip(u.chunks_exact_mut(w / 2))
        .zip(v.chunks_exact_mut(w / 2))
    {
        let (top, bottom) = pair.split_at_mut(w);
        let (f0, f1) = mask_rows
            .next()
            .map_or((&[][..], &[][..]), |row| row.split_at(w));
        let mut mask = f0.as_chunks::<2>().0.iter().zip(f1.as_chunks::<2>().0);
        let rows = top
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip(bottom.as_chunks_mut::<2>().0);
        for (([y00, y01], [y10, y11]), (cb, cr)) in rows.zip(u_row.iter_mut().zip(v_row)) {
            let dr = lut256(&tbl.cr_r_q10, *cr) + 512;
            let dg = lut256(&tbl.cb_g_q10, *cb) + lut256(&tbl.cr_g_q10, *cr) + 512;
            let db = lut256(&tbl.cb_b_q10, *cb) + 512;
            let falloffs = mask
                .next()
                .map_or([0; 4], |(&[a, b], &[c, d])| [a, b, c, d]);
            let (mut ar, mut ag, mut ab) = (0, 0, 0);
            for (y, f) in [y00, y01, y10, y11].into_iter().zip(falloffs) {
                let level = lut256(&tbl.y_q10, *y);
                let rgb = [dr, dg, db].map(|offset| ((level + offset) >> 10).clamp(0, 255) as u8);
                let [r, g, b] = grade(rgb, i32::from(f));
                // Q12 RGB to limited-range BT.709.
                *y =
                    (16 + ((11919 * r + 40097 * g + 4048 * b + 524_288) >> 20)).clamp(0, 255) as u8;
                ar += r;
                ag += g;
                ab += b;
            }
            let [r, g, b] = [ar, ag, ab].map(|sum| (sum + 2) >> 2);
            *cb = (128 + ((-6570 * r - 22104 * g + 28674 * b + 524_288) >> 20)).clamp(0, 255) as u8;
            *cr = (128 + ((28674 * r - 26046 * g - 2628 * b + 524_288) >> 20)).clamp(0, 255) as u8;
        }
    }
}
