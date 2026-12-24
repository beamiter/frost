// Fullscreen triangle within the placement viewport. The texture origin is top-left.
struct Vertex {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex fn vertex(@builtin(vertex_index) index: u32, @location(0) crop: vec4<f32>) -> Vertex {
    let uv = vec2<f32>(f32((index << 1u) & 2u), f32(index & 2u));
    return Vertex(vec4<f32>(uv * vec2(2.0, -2.0) + vec2(-1.0, 1.0), 0.0, 1.0), crop.xy + uv * crop.zw);
}

@group(0) @binding(0) var video: texture_2d<f32>;
@group(0) @binding(1) var video_sampler: sampler;

@fragment fn fragment(input: Vertex) -> @location(0) vec4<f32> {
    return textureSample(video, video_sampler, input.uv);
}
