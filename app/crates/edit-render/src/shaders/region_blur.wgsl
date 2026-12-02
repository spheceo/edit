// An adjustment's blur, second pass: the vertical half of the Gaussian over
// the horizontally blurred picture (`src`), laid over the unblurred one
// (`sharp`) inside the region, fading out over the feather beyond its edge.
//
// `shape`:
//   0 = ellipse Gaussian, 1 = rounded rect Gaussian, 2 = whole frame Gaussian,
//   3 = ellipse smooth fill (border-inward harmonic fill, zero inside smear),
//   4 = rounded rect smooth fill.

struct Region {
    dir: vec2f,
    texel: vec2f,
    sigma: f32,
    taps: f32,
    // 0 ellipse, 1 rounded rectangle, 2 whole frame, 3 ellipse smooth fill, 4 rect smooth fill.
    shape: f32,
    feather: f32,
    // Target px from the top-left.
    center: vec2f,
    half: vec2f,
    size: vec2f,
    amount: f32,
    // Block size (target px) when pixelated, else 0.
    mosaic: f32,
};

@group(0) @binding(0) var<uniform> r: Region;
@group(0) @binding(3) var sharp: texture_2d<f32>;

// Signed distance (px) from the region's edge, negative inside.
fn edge_distance(p: vec2f, geom_shape: f32) -> f32 {
    let half = max(r.half, vec2f(0.5));
    if (geom_shape > 0.5) {
        let corner = 0.2 * min(half.x, half.y);
        let q = abs(p) - half + corner;
        return length(max(q, vec2f(0.0))) + min(max(q.x, q.y), 0.0) - corner;
    }
    // An ellipse: the usual close estimate of the distance.
    let k0 = length(p / half);
    let k1 = length(p / (half * half));
    if (k1 < 1e-6) {
        return -min(half.x, half.y);
    }
    return k0 * (k0 - 1.0) / k1;
}

// Point on the clean outer ring just beyond the region boundary at angle `ang`.
fn ring_point(ang: f32, geom_shape: f32, pad: f32) -> vec2f {
    let dir = vec2f(cos(ang), sin(ang));
    let half = max(r.half, vec2f(1.0)) + vec2f(pad);
    if (geom_shape > 0.5) {
        let ax = max(abs(dir.x), 1e-4);
        let ay = max(abs(dir.y), 1e-4);
        let s = min(half.x / ax, half.y / ay);
        return dir * s;
    }
    return dir * half;
}

@fragment
fn fs(in: VsOut) -> @location(0) vec4f {
    let base = textureSampleLevel(sharp, samp, in.uv, 0.0);
    let is_smooth = r.shape >= 2.5;
    let geom_shape = select(r.shape, r.shape - 3.0, is_smooth);
    let p = in.uv * r.size - r.center;
    var cover = r.amount;
    if (is_smooth) {
        let d = edge_distance(p, geom_shape);
        let fw = max(r.feather, 1.0);
        if (d >= fw) {
            return base;
        }
        let t = clamp(d / fw, 0.0, 1.0);
        // Wide soft c^1.5 cosine feather matching edit-clean's smooth fill.
        let c = 0.5 + 0.5 * cos(3.14159265 * t);
        cover = cover * pow(c, 1.5);
    } else if (r.shape < 1.5) {
        let d = edge_distance(p, geom_shape);
        cover = cover * (1.0 - smoothstep(0.0, max(r.feather, 1.0), d));
    }
    // Outside the region and its feather: the sharp picture, no taps (and the
    // first pass drew only the region's box, so there's nothing to read).
    if (cover <= 0.0) {
        return base;
    }
    if (is_smooth) {
        // Border-inward harmonic fill: sample 16 clean points on the pre-blurred
        // outer ring around the region, weighted by inverse squared distance.
        // Never reads pixels inside the region, so logos/text/faces never smear.
        let pad = max(r.sigma * 1.5, 4.0);
        let eps = max(min(r.half.x, r.half.y) * 0.12, 4.0);
        let eps2 = eps * eps;
        var sum = vec4f(0.0);
        var wsum = 0.0;
        for (var i = 0; i < 16; i = i + 1) {
            let ang = f32(i) * (6.2831853 / 16.0);
            let rp = ring_point(ang, geom_shape, pad);
            let pos = clamp(r.center + rp, vec2f(1.0), r.size - vec2f(1.0));
            let diff = pos - (r.center + p);
            let w = 1.0 / (dot(diff, diff) + eps2);
            let suv = pos / r.size;
            sum = sum + textureSampleLevel(src, samp, suv, 0.0) * w;
            wsum = wsum + w;
        }
        return mix(base, sum / max(wsum, 1e-6), cover);
    }
    // Pixelated: every pixel of a block reads the block's middle.
    var uv = in.uv;
    if (r.mosaic > 0.0) {
        uv = (floor(in.uv * r.size / r.mosaic) + 0.5) * r.mosaic / r.size;
    }
    let n = i32(r.taps);
    let step = 3.0 * r.sigma / max(r.taps, 1.0);
    var sum = textureSampleLevel(src, samp, uv, 0.0);
    var total = 1.0;
    for (var i = 1; i <= n; i = i + 1) {
        let x = f32(i) * step;
        let w = exp(-(x * x) / (2.0 * r.sigma * r.sigma));
        let offset = r.dir * r.texel * x;
        sum = sum + (textureSampleLevel(src, samp, uv + offset, 0.0)
            + textureSampleLevel(src, samp, uv - offset, 0.0)) * w;
        total = total + 2.0 * w;
    }
    return mix(base, sum / total, cover);
}
