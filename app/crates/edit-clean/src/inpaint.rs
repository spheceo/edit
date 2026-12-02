//! Pure-Rust runner for aks's tiny temporal patch-inpainter.
//!
//! Loads `.aksin` weights exported by `train/export_weights.py` and runs the U-Net forward pass on
//! one crop at a time, single-threaded: callers parallelize across crops/frames with their own
//! worker threads, so the runner never starts a hidden thread pool that would fight aks's workers.
//!
//! The graph uses only: 3x3/1x1 conv (stride 1 or 2, via im2col + `gemm`), SiLU, nearest 2x
//! upsample, channel concat, residual add, and 2x2 pixel (un)shuffle.
//!
//! Tensors are planar f32 (C, H, W). Input channels, matching the Python model:
//! `T * 3` YUV planes for frames t-2s..t+2s (BT.601, FULL range 0..1: Y = luma, U/V centered at
//! 0.5 - decoder NV12 is usually video range and must be expanded first), then the center mask (or
//! one mask per frame when the model was trained with `mask_all`), then the opaque-task flag.
//!
//! With the default `a1-lumen` feature the production model is compiled in: [`Inpainter::builtin`].

use std::collections::HashMap;
use std::fmt;
use std::path::Path;

const MAGIC: &[u8; 8] = b"AKSIN001";

/// im2col strip budget in floats (~256 KB), so the column buffer stays in L2 cache.
const COL_STRIP_FLOATS: usize = 64 * 1024;

#[derive(Debug)]
pub struct Error(String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

fn err<T>(msg: impl Into<String>) -> Result<T, Error> {
    Err(Error(msg.into()))
}

fn f16_to_f32(bits: u16) -> f32 {
    let sign = ((bits >> 15) as u32) << 31;
    let exp = ((bits >> 10) & 0x1f) as u32;
    let frac = (bits & 0x3ff) as u32;
    let out = match exp {
        0 if frac == 0 => sign,
        0 => {
            // Subnormal half: renormalize into a normal f32.
            let mut e = 127 - 15 + 1;
            let mut f = frac;
            while f & 0x400 == 0 {
                f <<= 1;
                e -= 1;
            }
            sign | ((e as u32) << 23) | ((f & 0x3ff) << 13)
        }
        0x1f => sign | 0x7f80_0000 | (frac << 13),
        _ => sign | ((exp + 127 - 15) << 23) | (frac << 13),
    };
    f32::from_bits(out)
}

struct Conv {
    w: Vec<f32>, // (cout, cin * k * k) row-major
    b: Vec<f32>,
    cin: usize,
    cout: usize,
    k: usize,
    stride: usize,
}

struct ResBlock {
    conv1: Conv,
    conv2: Conv,
    skip: Option<Conv>,
}

/// Reusable per-thread buffers so steady-state inference does no large allocations for im2col.
#[derive(Default)]
pub struct Scratch {
    col: Vec<f32>,
}

/// A loaded inpainter. Immutable and `Sync`: share one across worker threads, give each its own [`Scratch`].
pub struct Inpainter {
    pub temporal_frames: usize,
    pub channels: [usize; 4],
    pub unshuffle: bool,
    /// One mask plane per window frame (else only the center frame's mask).
    pub mask_all: bool,
    /// Real frames between window frames (t - 2s .. t + 2s); callers build the window with this spacing.
    pub temporal_stride: usize,
    /// Signed frame offset of each window frame from the center (e.g. -6,-3,-1,0,1,3,6). Derived from
    /// `temporal_stride` for models exported without explicit offsets. Callers build the window from these.
    pub temporal_offsets: Vec<isize>,
    /// Blanked (opaque) hole pixels get a push-pull estimate from the visible pixels around them instead of zeros
    /// (models trained with `hole_fill: pushpull`); callers apply [`pushpull_fill`] per window frame.
    pub pushpull: bool,
    /// Decoder 2x upsampling: bilinear (half-pixel centers, PyTorch align_corners=False) or nearest.
    pub bilinear: bool,
    pub in_channels: usize,
    stem: Conv,
    enc0: ResBlock,
    down1: Conv,
    enc1: ResBlock,
    down2: Conv,
    enc2: ResBlock,
    down3: Conv,
    mid1: ResBlock,
    mid2: ResBlock,
    dec2: ResBlock,
    dec1: ResBlock,
    dec0: ResBlock,
    head: Conv,
    /// Optional full-res refinement convs on [draft (3), center (3), mask (1)].
    refine: Option<(Conv, Conv)>,
}

/// Models compiled into this build (see [`Inpainter::builtin`]).
pub const BUILTIN_MODELS: &[&str] = &[
    #[cfg(feature = "a1-lumen")]
    "a1-lumen",
];

/// a1-lumen weights: 1.4M-param student distilled from teacher v6_p2 (2026-12-02), f16.
#[cfg(feature = "a1-lumen")]
const A1_LUMEN: &[u8] = include_bytes!("../models/a1-lumen.aksin");

impl Inpainter {
    /// A model compiled into the binary by name (`"a1-lumen"`), or `None` if this build doesn't carry it.
    pub fn builtin(name: &str) -> Option<Result<Self, Error>> {
        let name = name
            .strip_suffix(".aksin")
            .unwrap_or(name)
            .replace('_', "-");
        match name.as_str() {
            #[cfg(feature = "a1-lumen")]
            "a1-lumen" => Some(Self::from_bytes(A1_LUMEN)),
            _ => None,
        }
    }

    pub fn load(path: impl AsRef<Path>) -> Result<Self, Error> {
        let raw = std::fs::read(path.as_ref())
            .map_err(|e| Error(format!("read {}: {e}", path.as_ref().display())))?;
        Self::from_bytes(&raw)
    }

    pub fn from_bytes(raw: &[u8]) -> Result<Self, Error> {
        if raw.len() < 12 || &raw[..8] != MAGIC {
            return err("not an AKSIN001 file");
        }
        let header_bytes: [u8; 4] = raw[8..12]
            .try_into()
            .map_err(|_| Error("truncated header length".into()))?;
        let header_len = u32::from_le_bytes(header_bytes) as usize;
        if raw.len() < 12 + header_len {
            return err("truncated AKSIN001 header");
        }
        let header: serde_json::Value = serde_json::from_slice(&raw[12..12 + header_len])
            .map_err(|e| Error(format!("bad header: {e}")))?;
        let data = &raw[12 + header_len..];

        let mut tensors: Tensors = HashMap::new();
        for t in header["tensors"]
            .as_array()
            .ok_or_else(|| Error("header has no tensors".into()))?
        {
            let name = t["name"].as_str().unwrap_or_default().to_string();
            let shape: Vec<usize> = t["shape"]
                .as_array()
                .ok_or_else(|| Error(format!("tensor '{name}' missing shape")))?
                .iter()
                .map(|v| {
                    v.as_u64()
                        .map(|n| n as usize)
                        .ok_or_else(|| Error(format!("tensor '{name}' invalid shape dim")))
                })
                .collect::<Result<_, _>>()?;
            let off = t["offset"]
                .as_u64()
                .ok_or_else(|| Error(format!("tensor '{name}' missing offset")))?
                as usize;
            let nbytes = t["nbytes"]
                .as_u64()
                .ok_or_else(|| Error(format!("tensor '{name}' missing nbytes")))?
                as usize;
            if data.len() < off.saturating_add(nbytes) {
                return err(format!("tensor '{name}' out of bounds"));
            }
            let bytes = &data[off..off + nbytes];
            let vals: Vec<f32> = match t["dtype"].as_str() {
                Some("f16") => bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| f16_to_f32(u16::from_le_bytes(*c)))
                    .collect(),
                Some("f32") => bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|c| f32::from_le_bytes(*c))
                    .collect(),
                other => return err(format!("unsupported dtype {other:?}")),
            };
            tensors.insert(name, (shape, vals));
        }

        let temporal_frames = header["temporal_frames"].as_u64().unwrap_or(5) as usize;
        let ch: Vec<usize> = header["channels"]
            .as_array()
            .ok_or_else(|| Error("header missing channels".into()))?
            .iter()
            .map(|v| {
                v.as_u64()
                    .map(|n| n as usize)
                    .ok_or_else(|| Error("invalid channel count".into()))
            })
            .collect::<Result<_, _>>()?;
        let channels = match ch.as_slice() {
            &[c0, c1, c2, c3] => [c0, c1, c2, c3],
            _ => return err("header channels must have 4 entries"),
        };
        let unshuffle = header["unshuffle"].as_bool().unwrap_or(false);
        let mask_all = header["mask_all"].as_bool().unwrap_or(false);
        let temporal_stride = header["temporal_stride"].as_u64().unwrap_or(1) as usize;
        let bilinear = header["upsample"].as_str() == Some("bilinear");
        let half = (temporal_frames / 2) as isize;
        let temporal_offsets: Vec<isize> = match header["temporal_offsets"].as_array() {
            Some(a) => a.iter().map(|v| v.as_i64().unwrap_or(0) as isize).collect(),
            None => (0..temporal_frames as isize)
                .map(|k| (k - half) * temporal_stride as isize)
                .collect(),
        };
        if temporal_offsets.len() != temporal_frames {
            return err("temporal_offsets length does not match temporal_frames");
        }
        let pushpull = header["hole_fill"].as_str() == Some("pushpull");

        let t = &mut tensors;
        let model = Inpainter {
            temporal_frames,
            channels,
            unshuffle,
            mask_all,
            temporal_stride,
            temporal_offsets,
            pushpull,
            bilinear,
            in_channels: temporal_frames * 3 + if mask_all { temporal_frames } else { 1 } + 1,
            stem: take(t, "stem", 1)?,
            enc0: block(t, "enc0")?,
            down1: take(t, "down1", 2)?,
            enc1: block(t, "enc1")?,
            down2: take(t, "down2", 2)?,
            enc2: block(t, "enc2")?,
            down3: take(t, "down3", 2)?,
            mid1: block(t, "mid1")?,
            mid2: block(t, "mid2")?,
            dec2: block(t, "dec2")?,
            dec1: block(t, "dec1")?,
            dec0: block(t, "dec0")?,
            head: take(t, "head", 1)?,
            refine: if header["refine"].as_u64().unwrap_or(0) > 0 {
                Some((take(t, "refine1", 1)?, take(t, "refine2", 1)?))
            } else {
                None
            },
        };
        Ok(model)
    }

    /// Crop height and width must be multiples of this.
    pub fn size_multiple(&self) -> usize {
        if self.unshuffle {
            16
        } else {
            8
        }
    }

    /// Multiply-accumulates for one forward pass at (h, w).
    pub fn macs(&self, h: usize, w: usize) -> u64 {
        let s = if self.unshuffle { 2 } else { 1 };
        let (h0, w0) = ((h / s) as u64, (w / s) as u64);
        let conv = |c: &Conv, hh: u64, ww: u64| (c.cout * c.cin * c.k * c.k) as u64 * hh * ww;
        let blk = |b: &ResBlock, hh: u64, ww: u64| {
            conv(&b.conv1, hh, ww)
                + conv(&b.conv2, hh, ww)
                + b.skip.as_ref().map_or(0, |c| conv(c, hh, ww))
        };
        self.refine.as_ref().map_or(0, |(r1, r2)| {
            conv(r1, h as u64, w as u64) + conv(r2, h as u64, w as u64)
        }) + conv(&self.stem, h0, w0)
            + blk(&self.enc0, h0, w0)
            + blk(&self.dec0, h0, w0)
            + conv(&self.head, h0, w0)
            + conv(&self.down1, h0 / 2, w0 / 2)
            + blk(&self.enc1, h0 / 2, w0 / 2)
            + blk(&self.dec1, h0 / 2, w0 / 2)
            + conv(&self.down2, h0 / 4, w0 / 4)
            + blk(&self.enc2, h0 / 4, w0 / 4)
            + blk(&self.dec2, h0 / 4, w0 / 4)
            + conv(&self.down3, h0 / 8, w0 / 8)
            + blk(&self.mid1, h0 / 8, w0 / 8)
            + blk(&self.mid2, h0 / 8, w0 / 8)
    }

    /// Run one crop. `input` is `(in_channels, h, w)` planar; returns the cleaned center frame `(3, h, w)` YUV,
    /// already composited: pixels outside the mask are the input center frame, untouched.
    pub fn forward(&self, input: &[f32], h: usize, w: usize, scratch: &mut Scratch) -> Vec<f32> {
        assert_eq!(input.len(), self.in_channels * h * w, "input size mismatch");
        assert!(
            h.is_multiple_of(self.size_multiple()) && w.is_multiple_of(self.size_multiple()),
            "crop must be a multiple of {}",
            self.size_multiple()
        );

        let (x, h0, w0) = if self.unshuffle {
            (pixel_unshuffle(input, self.in_channels, h, w), h / 2, w / 2)
        } else {
            (input.to_vec(), h, w)
        };

        let (mut s, _, _) = self.stem.run(&x, h0, w0, scratch);
        silu(&mut s);
        let e0 = self.enc0.run(&s, h0, w0, scratch);

        let (mut d, h1, w1) = self.down1.run(&e0, h0, w0, scratch);
        silu(&mut d);
        let e1 = self.enc1.run(&d, h1, w1, scratch);

        let (mut d, h2, w2) = self.down2.run(&e1, h1, w1, scratch);
        silu(&mut d);
        let e2 = self.enc2.run(&d, h2, w2, scratch);

        let (mut d, h3, w3) = self.down3.run(&e2, h2, w2, scratch);
        silu(&mut d);
        let m = self.mid1.run(&d, h3, w3, scratch);
        let m = self.mid2.run(&m, h3, w3, scratch);

        let ups = |x: &[f32], c: usize, h: usize, w: usize| {
            if self.bilinear {
                upsample2x_bilinear(x, c, h, w)
            } else {
                upsample2x(x, c, h, w)
            }
        };
        let up = concat(&ups(&m, self.channels[3], h3, w3), &e2);
        let d2 = self.dec2.run(&up, h2, w2, scratch);
        let up = concat(&ups(&d2, self.channels[2], h2, w2), &e1);
        let d1 = self.dec1.run(&up, h1, w1, scratch);
        let up = concat(&ups(&d1, self.channels[1], h1, w1), &e0);
        let d0 = self.dec0.run(&up, h0, w0, scratch);

        let (delta, _, _) = self.head.run(&d0, h0, w0, scratch);
        let mut delta = if self.unshuffle {
            pixel_shuffle(&delta, 12, h0, w0)
        } else {
            delta
        };

        // Residual over the center frame, clamped, then composited inside the mask only.
        let plane = h * w;
        let center = &input[(self.temporal_frames / 2) * 3 * plane..][..3 * plane];
        let mask_plane = self.temporal_frames * 3
            + if self.mask_all {
                self.temporal_frames / 2
            } else {
                0
            };
        let mask = &input[mask_plane * plane..][..plane];
        if let Some((r1, r2)) = &self.refine {
            let mut r = Vec::with_capacity(7 * plane);
            r.extend(center.iter().zip(&delta).map(|(c, d)| c + d));
            r.extend_from_slice(center);
            r.extend_from_slice(mask);
            let (mut a, _, _) = r1.run(&r, h, w, scratch);
            silu(&mut a);
            let (b, _, _) = r2.run(&a, h, w, scratch);
            delta.iter_mut().zip(&b).for_each(|(d, v)| *d += v);
        }
        let mut out = vec![0f32; 3 * plane];
        for c in 0..3 {
            for i in 0..plane {
                let base = center[c * plane + i];
                let m = mask[i];
                let pred = (base + delta[c * plane + i]).clamp(0.0, 1.0);
                out[c * plane + i] = base * (1.0 - m) + pred * m;
            }
        }
        out
    }
}

type Tensors = HashMap<String, (Vec<usize>, Vec<f32>)>;

fn take(t: &mut Tensors, name: &str, stride: usize) -> Result<Conv, Error> {
    let (shape, w) = t
        .remove(&format!("{name}.weight"))
        .ok_or(Error(format!("missing {name}.weight")))?;
    let (_, b) = t
        .remove(&format!("{name}.bias"))
        .ok_or(Error(format!("missing {name}.bias")))?;
    Ok(Conv {
        w,
        b,
        cout: shape[0],
        cin: shape[1],
        k: shape[2],
        stride,
    })
}

fn block(t: &mut Tensors, name: &str) -> Result<ResBlock, Error> {
    let conv1 = take(t, &format!("{name}.conv1"), 1)?;
    let conv2 = take(t, &format!("{name}.conv2"), 1)?;
    let skip = take(t, &format!("{name}.skip"), 1).ok();
    Ok(ResBlock { conv1, conv2, skip })
}

impl Conv {
    /// Returns (output, out_h, out_w). Output starts as the bias, then gemm accumulates W x im2col(x).
    fn run(
        &self,
        x: &[f32],
        h: usize,
        w: usize,
        scratch: &mut Scratch,
    ) -> (Vec<f32>, usize, usize) {
        let (ho, wo) = if self.k == 3 {
            ((h - 1) / self.stride + 1, (w - 1) / self.stride + 1)
        } else {
            (h, w)
        };
        let n = ho * wo;
        let kk = self.cin * self.k * self.k;
        let mut out = vec![0f32; self.cout * n];
        for (o, row) in out.chunks_exact_mut(n).enumerate() {
            row.fill(self.b[o]);
        }

        if self.k == 1 && self.stride == 1 {
            // 1x1 conv needs no im2col: x is already (cin x n).
            // SAFETY: out has len cout*n, self.w has len cout*kk, x has len kk*n (validated at load & entry).
            #[allow(unsafe_code)]
            unsafe {
                gemm::gemm(
                    self.cout,
                    n,
                    kk,
                    out.as_mut_ptr(),
                    1,
                    n as isize,
                    true,
                    self.w.as_ptr(),
                    1,
                    kk as isize,
                    x.as_ptr(),
                    1,
                    n as isize,
                    1.0,
                    1.0,
                    false,
                    false,
                    false,
                    gemm::Parallelism::None,
                );
            }
            return (out, ho, wo);
        }

        // im2col in horizontal strips of output rows sized to stay in L2 cache (~256 KB of columns):
        // one giant im2col buffer for a 960-wide subtitle band would be tens of MB and thrash memory.
        let rows_per_strip = (COL_STRIP_FLOATS / (kk * wo)).clamp(1, ho);
        let s = self.stride;
        let mut r0 = 0;
        while r0 < ho {
            let r1 = (r0 + rows_per_strip).min(ho);
            let ns = (r1 - r0) * wo;
            let col = &mut scratch.col;
            col.clear();
            col.resize(kk * ns, 0.0);
            for ci in 0..self.cin {
                let src = &x[ci * h * w..(ci + 1) * h * w];
                for ky in 0..3 {
                    for kx in 0..3 {
                        let dst = &mut col[((ci * 9) + ky * 3 + kx) * ns..][..ns];
                        for oy in r0..r1 {
                            let iy = (oy * s + ky) as isize - 1;
                            let drow = &mut dst[(oy - r0) * wo..(oy - r0 + 1) * wo];
                            if iy < 0 || iy >= h as isize {
                                drow.fill(0.0);
                                continue;
                            }
                            let srow = &src[iy as usize * w..(iy as usize + 1) * w];
                            if s == 1 {
                                // Shifted copy with zero padding at the row ends.
                                match kx {
                                    0 => {
                                        drow[0] = 0.0;
                                        drow[1..].copy_from_slice(&srow[..w - 1]);
                                    }
                                    1 => drow.copy_from_slice(srow),
                                    _ => {
                                        drow[..w - 1].copy_from_slice(&srow[1..]);
                                        drow[w - 1] = 0.0;
                                    }
                                }
                            } else {
                                for (ox, d) in drow.iter_mut().enumerate() {
                                    let ix = (ox * s + kx) as isize - 1;
                                    *d = if ix < 0 || ix >= w as isize {
                                        0.0
                                    } else {
                                        srow[ix as usize]
                                    };
                                }
                            }
                        }
                    }
                }
            }
            // out[:, strip] (cout x ns, row stride n) += W (cout x kk) * col (kk x ns); all row-major.
            // SAFETY: r0*wo + ns <= n, out has len cout*n, self.w has len cout*kk, scratch.col has len kk*ns.
            #[allow(unsafe_code)]
            unsafe {
                gemm::gemm(
                    self.cout,
                    ns,
                    kk,
                    out.as_mut_ptr().add(r0 * wo),
                    1,
                    n as isize,
                    true,
                    self.w.as_ptr(),
                    1,
                    kk as isize,
                    scratch.col.as_ptr(),
                    1,
                    ns as isize,
                    1.0,
                    1.0,
                    false,
                    false,
                    false,
                    gemm::Parallelism::None,
                );
            }
            r0 = r1;
        }
        (out, ho, wo)
    }
}

impl ResBlock {
    fn run(&self, x: &[f32], h: usize, w: usize, scratch: &mut Scratch) -> Vec<f32> {
        let (mut a, _, _) = self.conv1.run(x, h, w, scratch);
        silu(&mut a);
        let (mut b, _, _) = self.conv2.run(&a, h, w, scratch);
        match &self.skip {
            Some(s) => {
                let (sk, _, _) = s.run(x, h, w, scratch);
                b.iter_mut().zip(&sk).for_each(|(v, s)| *v += s);
            }
            None => b.iter_mut().zip(x).for_each(|(v, s)| *v += s),
        }
        silu(&mut b);
        b
    }
}

#[inline]
fn silu(x: &mut [f32]) {
    for v in x.iter_mut() {
        *v /= 1.0 + (-*v).exp();
    }
}

fn upsample2x(x: &[f32], c: usize, h: usize, w: usize) -> Vec<f32> {
    let (h2, w2) = (h * 2, w * 2);
    let mut out = vec![0f32; c * h2 * w2];
    for ci in 0..c {
        let src = &x[ci * h * w..(ci + 1) * h * w];
        let dst = &mut out[ci * h2 * w2..(ci + 1) * h2 * w2];
        for y in 0..h {
            let row = &mut dst[(2 * y) * w2..(2 * y + 1) * w2];
            for (xx, v) in src[y * w..(y + 1) * w].iter().enumerate() {
                row[2 * xx] = *v;
                row[2 * xx + 1] = *v;
            }
            let (top, bottom) = dst[(2 * y) * w2..(2 * y + 2) * w2].split_at_mut(w2);
            bottom.copy_from_slice(top);
        }
    }
    out
}

/// 2x bilinear upsample matching PyTorch `align_corners=False`: output pixel o samples input coordinate
/// (o + 0.5) / 2 - 0.5, clamped at the borders. For 2x this is fixed 0.25 / 0.75 weights.
fn upsample2x_bilinear(x: &[f32], c: usize, h: usize, w: usize) -> Vec<f32> {
    let (h2, w2) = (h * 2, w * 2);
    let mut out = vec![0f32; c * h2 * w2];
    let tap = |o: usize, n: usize| -> (usize, usize, f32) {
        let src = ((o as f32 + 0.5) * 0.5 - 0.5).max(0.0);
        let i0 = (src.floor() as usize).min(n - 1);
        let i1 = (i0 + 1).min(n - 1);
        (i0, i1, src - i0 as f32)
    };
    let xs: Vec<(usize, usize, f32)> = (0..w2).map(|o| tap(o, w)).collect();
    let mut row0 = vec![0f32; w2];
    let mut row1 = vec![0f32; w2];
    for ci in 0..c {
        let src = &x[ci * h * w..(ci + 1) * h * w];
        let dst = &mut out[ci * h2 * w2..(ci + 1) * h2 * w2];
        for oy in 0..h2 {
            let (y0, y1, fy) = tap(oy, h);
            for (ox, &(x0, x1, fx)) in xs.iter().enumerate() {
                row0[ox] = src[y0 * w + x0] * (1.0 - fx) + src[y0 * w + x1] * fx;
                row1[ox] = src[y1 * w + x0] * (1.0 - fx) + src[y1 * w + x1] * fx;
            }
            let d = &mut dst[oy * w2..(oy + 1) * w2];
            for ox in 0..w2 {
                d[ox] = row0[ox] * (1.0 - fy) + row1[ox] * fy;
            }
        }
    }
    out
}

fn concat(a: &[f32], b: &[f32]) -> Vec<f32> {
    let mut out = Vec::with_capacity(a.len() + b.len());
    out.extend_from_slice(a);
    out.extend_from_slice(b);
    out
}

/// (C, H, W) -> (4C, H/2, W/2), PyTorch channel order: c * 4 + dy * 2 + dx.
fn pixel_unshuffle(x: &[f32], c: usize, h: usize, w: usize) -> Vec<f32> {
    let (h2, w2) = (h / 2, w / 2);
    let mut out = vec![0f32; c * 4 * h2 * w2];
    for ci in 0..c {
        for dy in 0..2 {
            for dx in 0..2 {
                let dst = &mut out[(ci * 4 + dy * 2 + dx) * h2 * w2..][..h2 * w2];
                for y in 0..h2 {
                    let srow = &x[ci * h * w + (2 * y + dy) * w..][..w];
                    for xx in 0..w2 {
                        dst[y * w2 + xx] = srow[2 * xx + dx];
                    }
                }
            }
        }
    }
    out
}

/// (4C, H, W) -> (C, 2H, 2W); `c4` is the input channel count.
fn pixel_shuffle(x: &[f32], c4: usize, h: usize, w: usize) -> Vec<f32> {
    let c = c4 / 4;
    let (h2, w2) = (h * 2, w * 2);
    let mut out = vec![0f32; c * h2 * w2];
    for ci in 0..c {
        for dy in 0..2 {
            for dx in 0..2 {
                let src = &x[(ci * 4 + dy * 2 + dx) * h * w..][..h * w];
                for y in 0..h {
                    let drow = &mut out[ci * h2 * w2 + (2 * y + dy) * w2..][..w2];
                    for xx in 0..w {
                        drow[2 * xx + dx] = src[y * w + xx];
                    }
                }
            }
        }
    }
    out
}

/// Area-resample one axis of a planar (c, h, w) image (OpenCV INTER_AREA semantics for downscaling).
fn area_axis(x: &[f32], c: usize, h: usize, w: usize, nh: usize, nw: usize) -> Vec<f32> {
    // weights[i] = list of (src index, weight) for output i, for a length-n -> length-m reduction
    let weights = |n: usize, m: usize| -> Vec<Vec<(usize, f32)>> {
        let scale = n as f64 / m as f64;
        (0..m)
            .map(|i| {
                let (a, b) = (i as f64 * scale, (i + 1) as f64 * scale);
                let mut v = Vec::new();
                let mut j = a.floor() as usize;
                while (j as f64) < b && j < n {
                    let lo = a.max(j as f64);
                    let hi = b.min((j + 1) as f64);
                    if hi > lo {
                        v.push((j, ((hi - lo) / scale) as f32));
                    }
                    j += 1;
                }
                v
            })
            .collect()
    };
    let wy = weights(h, nh);
    let wx = weights(w, nw);
    let mut tmp = vec![0f32; c * h * nw];
    for ch in 0..c {
        for y in 0..h {
            let row = &x[(ch * h + y) * w..][..w];
            for (ox, ws) in wx.iter().enumerate() {
                tmp[(ch * h + y) * nw + ox] = ws.iter().map(|&(j, wt)| row[j] * wt).sum();
            }
        }
    }
    let mut out = vec![0f32; c * nh * nw];
    for ch in 0..c {
        for (oy, ws) in wy.iter().enumerate() {
            for ox in 0..nw {
                out[(ch * nh + oy) * nw + ox] = ws
                    .iter()
                    .map(|&(j, wt)| tmp[(ch * h + j) * nw + ox] * wt)
                    .sum();
            }
        }
    }
    out
}

/// Bilinear resize of a planar (c, h, w) image to (nh, nw), half-pixel centers, edge clamped (OpenCV INTER_LINEAR).
fn bilinear_resize(x: &[f32], c: usize, h: usize, w: usize, nh: usize, nw: usize) -> Vec<f32> {
    let taps = |n: usize, m: usize| -> Vec<(usize, usize, f32)> {
        let scale = n as f32 / m as f32;
        (0..m)
            .map(|i| {
                let s = ((i as f32 + 0.5) * scale - 0.5).max(0.0);
                let i0 = (s.floor() as usize).min(n - 1);
                let i1 = (i0 + 1).min(n - 1);
                (i0, i1, s - i0 as f32)
            })
            .collect()
    };
    let ty = taps(h, nh);
    let tx = taps(w, nw);
    let mut out = vec![0f32; c * nh * nw];
    for ch in 0..c {
        let p = &x[ch * h * w..][..h * w];
        for (oy, &(y0, y1, fy)) in ty.iter().enumerate() {
            for (ox, &(x0, x1, fx)) in tx.iter().enumerate() {
                let a = p[y0 * w + x0] * (1.0 - fx) + p[y0 * w + x1] * fx;
                let b = p[y1 * w + x0] * (1.0 - fx) + p[y1 * w + x1] * fx;
                out[(ch * nh + oy) * nw + ox] = a * (1.0 - fy) + b * fy;
            }
        }
    }
    out
}

/// Fill the pixels of a planar (3, h, w) frame where `hole[i]` is true with a smooth pull-push estimate from the
/// visible pixels (mirrors `corrupt.pushpull_fill` used in training).
pub fn pushpull_fill(img: &mut [f32], hole: &[bool], h: usize, w: usize) {
    let plane = h * w;
    if !hole.iter().any(|&b| b) {
        return;
    }
    let valid: Vec<f32> = hole.iter().map(|&b| if b { 0.0 } else { 1.0 }).collect();
    let mut levels: Vec<(Vec<f32>, Vec<f32>, usize, usize)> = Vec::new();
    let mut iv = vec![0f32; 3 * plane];
    for ch in 0..3 {
        for i in 0..plane {
            iv[ch * plane + i] = img[ch * plane + i] * valid[i];
        }
    }
    levels.push((iv, valid.clone(), h, w));
    while let Some((iv, vv, lh, lw)) = levels.last() {
        if lh.max(lw) <= &1 || vv.iter().cloned().fold(f32::INFINITY, f32::min) > 1e-6 {
            break;
        }
        let (nh, nw) = (lh.div_ceil(2).max(1), lw.div_ceil(2).max(1));
        let niv = area_axis(iv, 3, *lh, *lw, nh, nw);
        let nvv = area_axis(vv, 1, *lh, *lw, nh, nw);
        levels.push((niv, nvv, nh, nw));
    }
    // fallback: mean of the visible pixels
    let nvis = valid.iter().sum::<f32>();
    let mut mean = [0.5f32; 3];
    if nvis > 0.0 {
        for ch in 0..3 {
            mean[ch] = (0..plane)
                .map(|i| img[ch * plane + i] * valid[i])
                .sum::<f32>()
                / nvis;
        }
    }
    let Some((iv, vv, mut ch_h, mut ch_w)) = levels.last().cloned() else {
        return;
    };
    let lp = ch_h * ch_w;
    let mut cur = vec![0f32; 3 * lp];
    for c in 0..3 {
        for i in 0..lp {
            cur[c * lp + i] = if vv[i] > 1e-6 {
                iv[c * lp + i] / vv[i].max(1e-6)
            } else {
                mean[c]
            };
        }
    }
    for (iv, vv, lh, lw) in levels[..levels.len() - 1].iter().rev() {
        let up = bilinear_resize(&cur, 3, ch_h, ch_w, *lh, *lw);
        let lp = lh * lw;
        cur = vec![0f32; 3 * lp];
        for c in 0..3 {
            for i in 0..lp {
                cur[c * lp + i] = iv[c * lp + i] + up[c * lp + i] * (1.0 - vv[i].clamp(0.0, 1.0));
            }
        }
        ch_h = *lh;
        ch_w = *lw;
    }
    for c in 0..3 {
        for i in 0..plane {
            if hole[i] {
                img[c * plane + i] = cur[c * plane + i];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f16_roundtrip_values() {
        assert_eq!(f16_to_f32(0x3c00), 1.0);
        assert_eq!(f16_to_f32(0xc000), -2.0);
        assert_eq!(f16_to_f32(0x0000), 0.0);
        assert!((f16_to_f32(0x0001) - 5.960_464_5e-8).abs() < 1e-12);
    }

    #[test]
    fn shuffle_inverts_unshuffle() {
        let (c, h, w) = (3, 4, 6);
        let x: Vec<f32> = (0..c * h * w).map(|i| i as f32).collect();
        assert_eq!(
            pixel_shuffle(&pixel_unshuffle(&x, c, h, w), c * 4, h / 2, w / 2),
            x
        );
    }

    #[cfg(feature = "a1-lumen")]
    #[test]
    fn builtin_a1_lumen_loads_and_runs() {
        assert!(BUILTIN_MODELS.contains(&"a1-lumen"));
        assert!(Inpainter::builtin("nope").is_none());
        let m = Inpainter::builtin("a1-lumen").unwrap().unwrap();
        assert!(Inpainter::builtin("a1_lumen.aksin").is_some());
        assert_eq!(m.temporal_offsets, vec![-6, -3, -1, 0, 1, 3, 6]);
        assert!(m.mask_all && m.pushpull && m.bilinear);
        let (h, w) = (64, 64);
        let plane = h * w;
        let mut x = vec![0f32; m.in_channels * plane];
        for k in 0..m.temporal_frames {
            x[k * 3 * plane..(k * 3 + 1) * plane].fill(0.5);
            x[(k * 3 + 1) * plane..(k * 3 + 3) * plane].fill(0.5);
        }
        let mut s = Scratch::default();
        let y = m.forward(&x, h, w, &mut s);
        assert_eq!(y.len(), 3 * plane);
        assert!(
            y.iter().all(|v| (v - 0.5).abs() < 0.1),
            "fill drifted from flat gray"
        );
    }
}
