// --- backdrop blurs --- //

struct BlurParams {
    // The region copied out of the target, in device pixels.
    region: Bounds,
    bounds: Bounds,
    corner_radii: Corners,
    // How many device pixels a texel of the source and of the destination is.
    source_scale: f32,
    destination_scale: f32,
    // How far apart the samples are, in texels of the source.
    offset: f32,
    clip: u32,
}

@group(1) @binding(0) var<uniform> blur: BlurParams;
@group(1) @binding(1) var t_blur: texture_2d<f32>;
@group(1) @binding(2) var t_blur_sharp: texture_2d<f32>;
@group(1) @binding(3) var s_blur: sampler;

@vertex
fn vs_blur(@builtin(vertex_index) vertex_id: u32) -> @builtin(position) vec4<f32> {
    let unit_vertex = vec2<f32>(f32((vertex_id << 1u) & 2u), f32(vertex_id & 2u));
    return vec4<f32>(unit_vertex * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0);
}

// Every pass keeps the region at the source's origin; what is past the region isn't part of it.
fn blur_sample(texel: vec2<f32>) -> vec4<f32> {
    let last = max(blur.region.size / blur.source_scale - 0.5, vec2<f32>(0.5));
    let position = clamp(texel, vec2<f32>(0.5), last) / vec2<f32>(textureDimensions(t_blur));
    return textureSampleLevel(t_blur, s_blur, position, 0.0);
}

fn blur_down(texel: vec2<f32>) -> vec4<f32> {
    let h = blur.offset;
    return (blur_sample(texel) * 4.0
        + blur_sample(texel + vec2<f32>(-h, -h)) + blur_sample(texel + vec2<f32>(h, h))
        + blur_sample(texel + vec2<f32>(h, -h)) + blur_sample(texel + vec2<f32>(-h, h))) / 8.0;
}

fn blur_up(texel: vec2<f32>) -> vec4<f32> {
    let h = blur.offset;
    let straight = blur_sample(texel + vec2<f32>(-2.0 * h, 0.0))
        + blur_sample(texel + vec2<f32>(2.0 * h, 0.0))
        + blur_sample(texel + vec2<f32>(0.0, -2.0 * h))
        + blur_sample(texel + vec2<f32>(0.0, 2.0 * h));
    let diagonal = blur_sample(texel + vec2<f32>(-h, -h)) + blur_sample(texel + vec2<f32>(h, h))
        + blur_sample(texel + vec2<f32>(h, -h)) + blur_sample(texel + vec2<f32>(-h, h));
    return (straight + diagonal * 2.0) / 12.0;
}

@fragment
fn fs_blur_down(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    return blur_down(position.xy * blur.destination_scale / blur.source_scale);
}

@fragment
fn fs_blur_up(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    return blur_up(position.xy * blur.destination_scale / blur.source_scale);
}

// Back into the target, inside the box's corners and its clip. It replaces what was there, which
// may be translucent, rather than being blended over it.
@fragment
fn fs_blur_back(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let in_region = position.xy - blur.region.origin;
    let sharp = textureLoad(t_blur_sharp, vec2<i32>(in_region), 0);
    let blurred = blur_up(in_region / blur.source_scale);
    let alpha = saturate(0.5 - quad_sdf(position.xy, blur.bounds, blur.corner_radii))
        * clip_alpha(position.xy, blur.clip);
    return mix(sharp, blurred, alpha);
}
