// Draws a texture's next smaller level: each texel the average of four, weighted by alpha so that
// transparent texels lend no color. Levels are linear light; their format encodes it.

@group(0) @binding(0) var larger: texture_2d<f32>;

@vertex
fn vertex(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let x = f32((index << 1u) & 2u);
    let y = f32(index & 2u);
    return vec4(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
}

@fragment
fn fragment(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let last = vec2<i32>(textureDimensions(larger)) - 1;
    let corner = vec2<i32>(floor(position.xy)) * 2;
    var sum = vec4(0.0);
    for (var y = 0; y < 2; y++) {
        for (var x = 0; x < 2; x++) {
            let texel = textureLoad(larger, min(corner + vec2(x, y), last), 0);
            sum += vec4(texel.rgb * texel.a, texel.a);
        }
    }
    if sum.a <= 0.0 {
        return vec4(0.0);
    }
    return vec4(sum.rgb / sum.a, sum.a / 4.0);
}
