// Improved transparency's cloud stages (`core/blit_clouds.fsh`), appended to oit.wgsl: the
// clouds, already drawn into a colour and depth target of their own, fed to each stage.
@group(0) @binding(0) var clouds_color: texture_2d<f32>;
@group(0) @binding(1) var clouds_depth: texture_2d<f32>;

@vertex fn vs_oit_blit_clouds(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    return vec4(f32((i << 1u) & 2u) * 2.0 - 1.0, f32(i & 2u) * 2.0 - 1.0, 0.0, 1.0);
}

struct OitBlit {
    @location(0) color: vec4<f32>,
    @builtin(frag_depth) depth: f32,
}
struct OitBlitCoefficients {
    @location(0) first: vec4<f32>,
    @location(1) second: vec4<f32>,
    @builtin(frag_depth) depth: f32,
}

// The clouds' colour, no longer premultiplied by the blend over the clear.
fn oit_blit_color(pixel: vec2<i32>) -> vec4<f32> {
    let color = textureLoad(clouds_color, pixel, 0);
    if color.a <= 0.0 { discard; }
    return vec4(color.rgb / color.a, color.a);
}
// The fragment's clip position at the clouds' own depth.
fn oit_blit_clip(pos: vec4<f32>) -> vec4<f32> {
    return vec4(pos.xy, textureLoad(clouds_depth, vec2<i32>(pos.xy), 0).r, pos.w);
}
@fragment fn fs_oit_blit_clouds_bounds(@builtin(position) pos: vec4<f32>) -> OitBlit {
    let color = oit_blit_color(vec2<i32>(pos.xy));
    let clip = oit_blit_clip(pos);
    return OitBlit(oit_bounds_fragment(color.a, clip), clip.z);
}
@fragment fn fs_oit_blit_clouds_transmittance(@builtin(position) pos: vec4<f32>) -> OitBlitCoefficients {
    let color = oit_blit_color(vec2<i32>(pos.xy));
    let clip = oit_blit_clip(pos);
    let bins = oit_transmittance_fragment(color.a, clip);
    return OitBlitCoefficients(bins.first, bins.second, clip.z);
}
@fragment fn fs_oit_blit_clouds_accumulate(@builtin(position) pos: vec4<f32>) -> OitBlit {
    let color = oit_blit_color(vec2<i32>(pos.xy));
    let clip = oit_blit_clip(pos);
    return OitBlit(oit_accumulate_fragment(color, clip), clip.z);
}
