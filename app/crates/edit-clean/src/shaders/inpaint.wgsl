// Compute shaders for running `edit-clean`'s temporal patch-inpainter (`a1-lumen` U-Net)
// on the GPU via `wgpu` (Vulkan on Linux, Metal on macOS).
//
// Tensor layout everywhere is batched planar f32: `(B, C, H, W)`, contiguous in row-major order.

struct ConvParams {
    batch: u32,
    cin: u32,
    cout: u32,
    hin: u32,
    win: u32,
    ho: u32,
    wo: u32,
    k_size: u32,
    stride: u32,
    // bit 0: add residual buffer (same shape as output)
    // bit 1: apply SiLU activation
    flags: u32,
    _pad0: u32,
    _pad1: u32,
};

@group(0) @binding(0) var<uniform> cp: ConvParams;
@group(0) @binding(1) var<storage, read> conv_x: array<f32>;
@group(0) @binding(2) var<storage, read> conv_w: array<f32>;
@group(0) @binding(3) var<storage, read> conv_b: array<f32>;
@group(0) @binding(4) var<storage, read> conv_res: array<f32>;
@group(0) @binding(5) var<storage, read_write> conv_out: array<f32>;

// Tiled implicit-GEMM 2D convolution (`32 x 32` output tile, `K` step `16`, `4 x 4` per thread).
// Shared memory per workgroup is 4 KB (`sh_w` + `sh_x`), keeping occupancy high on both
// NVIDIA Vulkan and Apple Metal while requiring zero im2col scratch memory.
var<workgroup> sh_w: array<f32, 512>; // 32 (cout) x 16 (k)
var<workgroup> sh_x: array<f32, 512>; // 16 (k)    x 32 (n = batch * ho * wo)

@compute @workgroup_size(8, 8, 1)
fn conv2d(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let lx = lid.x;
    let ly = lid.y;
    let tid = ly * 8u + lx;

    let base_n = wid.x * 32u;
    let base_m = wid.y * 32u;

    let hw_in = cp.hin * cp.win;
    let hw_out = cp.ho * cp.wo;
    let total_n = cp.batch * hw_out;
    let kk_total = cp.cin * cp.k_size * cp.k_size;

    var acc0: vec4<f32> = vec4<f32>(0.0);
    var acc1: vec4<f32> = vec4<f32>(0.0);
    var acc2: vec4<f32> = vec4<f32>(0.0);
    var acc3: vec4<f32> = vec4<f32>(0.0);

    // Precompute spatial coordinates for this thread's `sh_x` column (`rn` is invariant across `s` and `k0` since 64 % 32 == 0).
    let x_rn = tid & 31u;
    let x_n_idx = base_n + x_rn;
    let x_n_valid = x_n_idx < total_n;
    let x_bi = select(0u, x_n_idx / hw_out, x_n_valid);
    let x_rem = select(0u, x_n_idx - x_bi * hw_out, x_n_valid);
    let x_oy = x_rem / cp.wo;
    let x_ox = x_rem - x_oy * cp.wo;
    let x_bi_base = x_bi * cp.cin;
    let x_oy_s = i32(x_oy * cp.stride) - 1;
    let x_ox_s = i32(x_ox * cp.stride) - 1;
    let w_rk_off = tid & 15u;
    let w_rm0 = tid >> 4u;
    let x_rk0 = tid >> 5u;

    for (var k0: u32 = 0u; k0 < kk_total; k0 += 16u) {
        let w_k_idx = k0 + w_rk_off;
        let w_k_valid = w_k_idx < kk_total;
        for (var s: u32 = 0u; s < 8u; s++) {
            let idx = tid + s * 64u;
            let oc = base_m + w_rm0 + s * 4u;
            if (oc < cp.cout && w_k_valid) {
                sh_w[idx] = conv_w[oc * kk_total + w_k_idx];
            } else {
                sh_w[idx] = 0.0;
            }
        }

        if (cp.k_size == 1u) {
            let x_pix = x_oy * cp.win + x_ox;
            for (var s: u32 = 0u; s < 8u; s++) {
                let idx = tid + s * 64u;
                let k_idx = k0 + x_rk0 + s * 2u;
                if (x_n_valid && k_idx < kk_total) {
                    sh_x[idx] = conv_x[(x_bi_base + k_idx) * hw_in + x_pix];
                } else {
                    sh_x[idx] = 0.0;
                }
            }
        } else {
            let k_start = k0 + x_rk0;
            var ci = k_start / 9u;
            let krem = k_start - ci * 9u;
            var ky = krem / 3u;
            var kx = krem - ky * 3u;
            for (var s: u32 = 0u; s < 8u; s++) {
                let idx = tid + s * 64u;
                let k_idx = k_start + s * 2u;
                var v: f32 = 0.0;
                if (x_n_valid && k_idx < kk_total) {
                    let iy = x_oy_s + i32(ky);
                    let ix = x_ox_s + i32(kx);
                    if (iy >= 0 && iy < i32(cp.hin) && ix >= 0 && ix < i32(cp.win)) {
                        v = conv_x[(x_bi_base + ci) * hw_in + u32(iy) * cp.win + u32(ix)];
                    }
                }
                sh_x[idx] = v;
                kx += 2u;
                if (kx >= 3u) {
                    kx -= 3u;
                    ky += 1u;
                    if (ky >= 3u) {
                        ky = 0u;
                        ci += 1u;
                    }
                }
            }
        }

        workgroupBarrier();

        let row0 = (ly * 4u + 0u) * 16u;
        let row1 = (ly * 4u + 1u) * 16u;
        let row2 = (ly * 4u + 2u) * 16u;
        let row3 = (ly * 4u + 3u) * 16u;
        let col0 = lx * 4u;

        for (var kk: u32 = 0u; kk < 16u; kk++) {
            let x_base = kk * 32u + col0;
            let xv = vec4<f32>(
                sh_x[x_base + 0u],
                sh_x[x_base + 1u],
                sh_x[x_base + 2u],
                sh_x[x_base + 3u],
            );
            acc0 = fma(vec4<f32>(sh_w[row0 + kk]), xv, acc0);
            acc1 = fma(vec4<f32>(sh_w[row1 + kk]), xv, acc1);
            acc2 = fma(vec4<f32>(sh_w[row2 + kk]), xv, acc2);
            acc3 = fma(vec4<f32>(sh_w[row3 + kk]), xv, acc3);
        }

        workgroupBarrier();
    }

    let add_res = (cp.flags & 1u) != 0u;
    let do_silu = (cp.flags & 2u) != 0u;

    let accs = array<vec4<f32>, 4>(acc0, acc1, acc2, acc3);
    for (var r: u32 = 0u; r < 4u; r++) {
        let oc = base_m + ly * 4u + r;
        if (oc >= cp.cout) {
            continue;
        }
        let bias = conv_b[oc];
        let row_acc = accs[r];
        for (var c: u32 = 0u; c < 4u; c++) {
            let n_idx = base_n + lx * 4u + c;
            if (n_idx >= total_n) {
                continue;
            }
            let bi = n_idx / hw_out;
            let rem = n_idx - bi * hw_out;
            let out_pos = (bi * cp.cout + oc) * hw_out + rem;
            var val = row_acc[c] + bias;
            if (add_res) {
                val += conv_res[out_pos];
            }
            if (do_silu) {
                val = val / (1.0 + exp(-val));
            }
            conv_out[out_pos] = val;
        }
    }
}

struct OpParams {
    batch: u32,
    c0: u32,
    c1: u32,
    h: u32,
    w: u32,
    mode: u32,
    extra0: u32,
    extra1: u32,
};

@group(0) @binding(0) var<uniform> op: OpParams;
@group(0) @binding(1) var<storage, read> op_a: array<f32>;
@group(0) @binding(2) var<storage, read> op_b: array<f32>;
@group(0) @binding(3) var<storage, read_write> op_out: array<f32>;

// `(B, C, H, W) -> (B, 4C, H/2, W/2)` matching PyTorch `pixel_unshuffle`.
@compute @workgroup_size(256, 1, 1)
fn pixel_unshuffle(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(workgroup_id) wid: vec3<u32>,
) {
    let bi = wid.y;
    let h2 = op.h >> 1u;
    let w2 = op.w >> 1u;
    let hw2 = h2 * w2;
    let c_out = op.c0 * 4u;
    let per_batch = c_out * hw2;
    let i = gid.x;
    if (bi >= op.batch || i >= per_batch) {
        return;
    }
    let oc = i / hw2;
    let rem = i - oc * hw2;
    let hy = rem / w2;
    let hx = rem - hy * w2;
    let ci = oc >> 2u;
    let sub = oc & 3u;
    let dy = sub >> 1u;
    let dx = sub & 1u;
    let src_idx = (bi * op.c0 + ci) * (op.h * op.w) + (2u * hy + dy) * op.w + (2u * hx + dx);
    op_out[bi * per_batch + i] = op_a[src_idx];
}

// `(B, 4C, H, W) -> (B, C, 2H, 2W)` matching PyTorch `pixel_shuffle`.
// `op.c0` = output channels `C`, `op.h`/`op.w` = input `(H, W)`.
@compute @workgroup_size(256, 1, 1)
fn pixel_shuffle(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(workgroup_id) wid: vec3<u32>,
) {
    let bi = wid.y;
    let h2 = op.h * 2u;
    let w2 = op.w * 2u;
    let hw2 = h2 * w2;
    let hw = op.h * op.w;
    let per_batch = op.c0 * hw2;
    let i = gid.x;
    if (bi >= op.batch || i >= per_batch) {
        return;
    }
    let ch = i / hw2;
    let rem = i - ch * hw2;
    let oy = rem / w2;
    let ox = rem - oy * w2;
    let sc = ch * 4u + (oy & 1u) * 2u + (ox & 1u);
    op_out[bi * per_batch + i] = op_a[(bi * (op.c0 * 4u) + sc) * hw + (oy >> 1u) * op.w + (ox >> 1u)];
}

// 2x upsample `op_a` `(B, c0, h, w)` (bilinear align_corners=False if mode==1 else nearest)
// concatenated along channels with `op_b` `(B, c1, 2h, 2w)` into `(B, c0 + c1, 2h, 2w)`.
@compute @workgroup_size(256, 1, 1)
fn upsample2x_concat(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(workgroup_id) wid: vec3<u32>,
) {
    let bi = wid.y;
    let h2 = op.h * 2u;
    let w2 = op.w * 2u;
    let hw = op.h * op.w;
    let hw2 = h2 * w2;
    let c_tot = op.c0 + op.c1;
    let per_batch = c_tot * hw2;
    let i = gid.x;
    if (bi >= op.batch || i >= per_batch) {
        return;
    }
    let oc = i / hw2;
    let rem = i - oc * hw2;
    var val: f32;
    if (oc < op.c0) {
        let oy = rem / w2;
        let ox = rem - oy * w2;
        let base = (bi * op.c0 + oc) * hw;
        if (op.mode == 1u) {
            let sy = max((f32(oy) + 0.5) * 0.5 - 0.5, 0.0);
            let y0 = min(u32(floor(sy)), op.h - 1u);
            let y1 = min(y0 + 1u, op.h - 1u);
            let fy = sy - f32(y0);

            let sx = max((f32(ox) + 0.5) * 0.5 - 0.5, 0.0);
            let x0 = min(u32(floor(sx)), op.w - 1u);
            let x1 = min(x0 + 1u, op.w - 1u);
            let fx = sx - f32(x0);

            let r0 = op_a[base + y0 * op.w + x0] * (1.0 - fx) + op_a[base + y0 * op.w + x1] * fx;
            let r1 = op_a[base + y1 * op.w + x0] * (1.0 - fx) + op_a[base + y1 * op.w + x1] * fx;
            val = r0 * (1.0 - fy) + r1 * fy;
        } else {
            val = op_a[base + (oy >> 1u) * op.w + (ox >> 1u)];
        }
    } else {
        val = op_b[(bi * op.c1 + (oc - op.c0)) * hw2 + rem];
    }
    op_out[bi * per_batch + i] = val;
}

// Optional full-res refine prep: builds `(B, 7, H, W)` = `[center + delta, center, mask]`.
// `op_a` = network input `(B, c0, H, W)`, `op_b` = raw delta (`(B, 12, H/2, W/2)` if mode==1 else `(B, 3, H, W)`).
@compute @workgroup_size(256, 1, 1)
fn refine_pack(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(workgroup_id) wid: vec3<u32>,
) {
    let bi = wid.y;
    let hw = op.h * op.w;
    let per_batch = 7u * hw;
    let i = gid.x;
    if (bi >= op.batch || i >= per_batch) {
        return;
    }
    let ch = i / hw;
    let rem = i - ch * hw;
    var val: f32;
    if (ch < 3u) {
        let base = op_a[(bi * op.c0 + (op.c1 + ch)) * hw + rem];
        var d: f32;
        if (op.mode == 1u) {
            let oy = rem / op.w;
            let ox = rem - oy * op.w;
            let h2 = op.h >> 1u;
            let w2 = op.w >> 1u;
            let sc = ch * 4u + (oy & 1u) * 2u + (ox & 1u);
            d = op_b[(bi * 12u + sc) * (h2 * w2) + (oy >> 1u) * w2 + (ox >> 1u)];
        } else {
            d = op_b[(bi * 3u + ch) * hw + rem];
        }
        val = base + d;
    } else if (ch < 6u) {
        val = op_a[(bi * op.c0 + (op.c1 + (ch - 3u))) * hw + rem];
    } else {
        val = op_a[(bi * op.c0 + op.extra0) * hw + rem];
    }
    op_out[bi * per_batch + i] = val;
}

// Fused pixel_shuffle (when mode==1) + residual add over center frame + clamp + mask composite.
// `op_a` = network input `(B, c0, H, W)` (`c1` = center Y channel offset, `extra0` = mask channel offset).
// `op_b` = delta (`(B, 12, H/2, W/2)` if mode==1 else `(B, 3, H, W)`).
// `op_out` = cleaned center frame `(B, 3, H, W)`.
@compute @workgroup_size(256, 1, 1)
fn shuffle_composite(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(workgroup_id) wid: vec3<u32>,
) {
    let bi = wid.y;
    let hw = op.h * op.w;
    let per_batch = 3u * hw;
    let i = gid.x;
    if (bi >= op.batch || i >= per_batch) {
        return;
    }
    let ch = i / hw;
    let rem = i - ch * hw;
    let base = op_a[(bi * op.c0 + (op.c1 + ch)) * hw + rem];
    let m = op_a[(bi * op.c0 + op.extra0) * hw + rem];
    var d: f32;
    if (op.mode == 1u) {
        let oy = rem / op.w;
        let ox = rem - oy * op.w;
        let h2 = op.h >> 1u;
        let w2 = op.w >> 1u;
        let sc = ch * 4u + (oy & 1u) * 2u + (ox & 1u);
        d = op_b[(bi * 12u + sc) * (h2 * w2) + (oy >> 1u) * w2 + (ox >> 1u)];
    } else {
        d = op_b[(bi * 3u + ch) * hw + rem];
    }
    let pred = clamp(base + d, 0.0, 1.0);
    op_out[bi * per_batch + i] = base * (1.0 - m) + pred * m;
}
