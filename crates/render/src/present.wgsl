// Copies the finished target to the window, pixel for pixel.

@group(0) @binding(0) var target_pixels: texture_2d<f32>;

// Whether the window's format leaves the sRGB encoding to the shader.
override ENCODE: bool;
// 0 = Opaque, 1 = PreMultiplied, 2 = PostMultiplied.
override ALPHA_MODE: u32;

fn encode(color: vec3<f32>) -> vec3<f32> {
    let high = pow(color, vec3(1.0 / 2.4)) * 1.055 - 0.055;
    return select(high, color * 12.92, color <= vec3(0.0031308));
}

@vertex
fn vertex(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let x = f32((index << 1u) & 2u);
    let y = f32(index & 2u);
    return vec4(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
}

@fragment
fn fragment(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let tex = textureLoad(target_pixels, vec2<i32>(floor(position.xy)), 0);
    if ALPHA_MODE == 0u {
        if !ENCODE {
            return vec4(tex.rgb, 1.0);
        }
        return vec4(encode(tex.rgb), 1.0);
    }
    if tex.a <= 0.0 {
        return vec4(0.0, 0.0, 0.0, 0.0);
    }
    let straight = clamp(tex.rgb / tex.a, vec3(0.0), vec3(1.0));
    if !ENCODE {
        if ALPHA_MODE == 1u {
            return vec4(tex.rgb, tex.a);
        }
        return vec4(straight, tex.a);
    }
    let srgb = encode(straight);
    if ALPHA_MODE == 1u {
        return vec4(srgb * tex.a, tex.a);
    }
    return vec4(srgb, tex.a);
}
