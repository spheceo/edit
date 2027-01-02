// A decoded frame's BT.709 TV-range 4:2:0 planes into the video's RGBA
// texture. Match the decoder that supplied BGRA before the planar path.

@group(0) @binding(0) var luma: texture_2d<f32>;
@group(0) @binding(1) var blue: texture_2d<f32>;
@group(0) @binding(2) var red: texture_2d<f32>;

const KR: f32 = 0.2126;
const KB: f32 = 0.0722;
const KG: f32 = 1.0 - KR - KB;

@vertex
fn vs(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let uv = vec2<f32>(f32((index << 1u) & 2u), f32(index & 2u));
    return vec4<f32>(uv * 2.0 - 1.0, 0.0, 1.0);
}

// FFmpeg repeats each chroma sample over its 2x2 block and truncates RGB.
@fragment
fn fs(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let at = vec2<u32>(position.xy);
    let y = (textureLoad(luma, at, 0).r * 255.0 - 16.0) / 219.0;
    let cb = (textureLoad(blue, at / 2u, 0).r * 255.0 - 128.0) / 224.0;
    let cr = (textureLoad(red, at / 2u, 0).r * 255.0 - 128.0) / 224.0;
    let r = y + 2.0 * (1.0 - KR) * cr;
    let b = y + 2.0 * (1.0 - KB) * cb;
    let g = (y - KR * r - KB * b) / KG;
    let rgb = floor(clamp(vec3<f32>(r, g, b), vec3<f32>(0.0), vec3<f32>(1.0)) * 255.0 + 0.001);
    return vec4<f32>(rgb / 255.0, 1.0);
}

fn chroma(at: vec2<u32>) -> vec2<f32> {
    return vec2<f32>(textureLoad(blue, at, 0).r, textureLoad(red, at, 0).r);
}

// CoreVideo places each sample at the top left of the block. At odd
// coordinates it averages the neighbours, truncating once after both axes.
// The two positions coincide on even pixels and at the last row or column.
@fragment
fn fs_core_video(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let at = vec2<u32>(position.xy);
    let a = at / 2u;
    let b = min((at + vec2<u32>(1u)) / 2u, textureDimensions(blue) - vec2<u32>(1u));
    let sum = chroma(a) + chroma(vec2<u32>(a.x, b.y)) + chroma(vec2<u32>(b.x, a.y)) + chroma(b);
    let uv = floor(sum * (255.0 / 4.0) + 0.001);

    // BT.709 in Q12 with the chroma scale and midpoint measured against
    // AVAssetReader's BGRA output. Truncating RGB darkens midtones.
    let y = (round(textureLoad(luma, at, 0).r * 255.0) - 16.0) * 4769.0;
    let c = (uv - vec2<f32>(128.125)) * (255.0 / 256.0);
    let rgb = vec3<f32>(y) + vec3<f32>(7343.0 * c.y, -873.0 * c.x - 2183.0 * c.y, 8652.0 * c.x);
    return vec4<f32>(floor(rgb / 4096.0 + 0.5) / 255.0, 1.0);
}
