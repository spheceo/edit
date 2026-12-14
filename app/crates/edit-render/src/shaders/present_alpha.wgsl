// Final pass of a see-through frame (`Renderer::set_see_through`): the
// composite as it is, its colour premultiplied and its alpha kept.

@fragment
fn fs(in: VsOut) -> @location(0) vec4f {
    let c = clamp(textureSampleLevel(src, samp, in.uv, 0.0), vec4f(0.0), vec4f(1.0));
    return vec4f(min(c.rgb, vec3f(c.a)), c.a);
}
