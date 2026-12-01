// Copies the finished target to the window, pixel for pixel.

@group(0) @binding(0) var target_pixels: texture_2d<f32>;

// Whether the window's format leaves the sRGB encoding to the shader.
override ENCODE: bool;

@vertex
fn vertex(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let x = f32((index << 1u) & 2u);
    let y = f32(index & 2u);
    return vec4(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
}

@fragment
fn fragment(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let color = textureLoad(target_pixels, vec2<i32>(floor(position.xy)), 0).rgb;
    if !ENCODE {
        return vec4(color, 1.0);
    }
    let high = pow(color, vec3(1.0 / 2.4)) * 1.055 - 0.055;
    return vec4(select(high, color * 12.92, color <= vec3(0.0031308)), 1.0);
}
