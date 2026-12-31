//! Zero-swizzle opaque-alpha blit shader for IronRDP `0x00RRGGBB` textures
//! uploaded directly into `wgpu::TextureFormat::Bgra8Unorm`, with UV sub-rect
//! support for zero-overflow `1:1` viewport scrolling.

struct BlitUniform {
    // xy = uv_min, zw = uv_max
    uv_bounds: vec4<f32>,
}

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@group(0) @binding(0)
var desktop_tex: texture_2d<f32>;

@group(0) @binding(1)
var desktop_sampler: sampler;

@group(0) @binding(2)
var<uniform> blit: BlitUniform;

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VsOut {
    // Full-viewport triangle covering [-1, 1] x [-1, 1] with base UVs in [0, 1].
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    var base_uvs = array<vec2<f32>, 3>(
        vec2<f32>(0.0, 1.0),
        vec2<f32>(2.0, 1.0),
        vec2<f32>(0.0, -1.0),
    );

    let uv_min = blit.uv_bounds.xy;
    let uv_max = blit.uv_bounds.zw;

    var out: VsOut;
    out.pos = vec4<f32>(positions[idx], 0.0, 1.0);
    out.uv = mix(uv_min, uv_max, base_uvs[idx]);
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let rgb = textureSample(desktop_tex, desktop_sampler, in.uv).rgb;
    // IronRDP packs `0x00RRGGBB` (alpha byte = 0x00); force opaque 1.0 here
    // so zero CPU pixel swizzling is required on upload.
    return vec4<f32>(rgb, 1.0);
}
