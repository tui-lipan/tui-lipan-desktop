// Draws quads: fills, glyphs and patterned lines. Quads are whole pixels, and every pixel is derived
// from its window position, so clipping a quad never changes what it draws.

struct Frame {
    size: vec2<f32>,
    cell_width: f32,
    padding: f32,
}

@group(0) @binding(0) var<uniform> frame: Frame;
@group(0) @binding(1) var masks: texture_2d_array<f32>;
@group(0) @binding(2) var colors: texture_2d_array<f32>;

// Kinds, as in quads.rs.
const FILL: u32 = 0u;
const MASK: u32 = 1u;
const COLOR: u32 = 2u;
const DOTTED: u32 = 3u;
const DASHED: u32 = 4u;
const CURLY: u32 = 5u;

const TAU: f32 = 6.283185307;

struct Quad {
    @builtin(vertex_index) corner: u32,
    // Left, top, right, bottom.
    @location(0) area: vec4<i32>,
    // Glyphs: added to the window position to get the texel. Lines: where the pattern starts.
    @location(1) anchor: vec2<i32>,
    // Kind; atlas page, or the line's thickness; height of a curly line.
    @location(2) info: vec4<u32>,
    @location(3) color: vec4<f32>,
    // What the quad is drawn over.
    @location(4) under: vec4<f32>,
}

struct Fragment {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) anchor: vec2<i32>,
    @location(1) @interpolate(flat) info: vec4<u32>,
    // Linear, straight alpha.
    @location(2) @interpolate(flat) color: vec4<f32>,
    @location(3) @interpolate(flat) under: vec4<f32>,
}

fn decode(c: vec3<f32>) -> vec3<f32> {
    return select(pow((c + 0.055) / 1.055, vec3(2.4)), c / 12.92, c <= vec3(0.04045));
}

fn decode1(c: f32) -> f32 {
    return decode(vec3(c)).x;
}

fn encode1(c: f32) -> f32 {
    if c <= 0.0031308 {
        return c * 12.92;
    }
    return pow(c, 1.0 / 2.4) * 1.055 - 0.055;
}

fn luminance(c: vec3<f32>) -> f32 {
    return dot(c, vec3(0.2126, 0.7152, 0.0722));
}

// See blend.rs.
fn corrected(coverage: f32, color: vec3<f32>, under: vec3<f32>) -> f32 {
    let top = luminance(color);
    let bottom = luminance(under);
    if abs(top - bottom) <= 0.001 {
        return coverage;
    }
    let wanted = decode1(encode1(top) * coverage + encode1(bottom) * (1.0 - coverage));
    return clamp((wanted - bottom) / (top - bottom), 0.0, 1.0);
}

@vertex
fn vertex(quad: Quad) -> Fragment {
    let right = (quad.corner & 1u) == 1u;
    let bottom = (quad.corner & 2u) == 2u;
    let x = f32(select(quad.area.x, quad.area.z, right));
    let y = f32(select(quad.area.y, quad.area.w, bottom));
    var out: Fragment;
    out.position = vec4(x / frame.size.x * 2.0 - 1.0, 1.0 - y / frame.size.y * 2.0, 0.0, 1.0);
    out.anchor = quad.anchor;
    out.info = quad.info;
    out.color = vec4(decode(quad.color.rgb), quad.color.a);
    out.under = vec4(decode(quad.under.rgb), 1.0);
    return out;
}

// Position from the start of the pattern: the surface's left edge and the line's top.
fn curl(at: vec2<f32>, thickness: f32, height: f32) -> f32 {
    let swing = (height - thickness) / 2.0;
    let angle = at.x / frame.cell_width * TAU;
    let slope = swing * TAU / frame.cell_width * cos(angle);
    let distance = abs(at.y - height / 2.0 + swing * sin(angle)) / sqrt(1.0 + slope * slope);
    return clamp(thickness / 2.0 + 0.5 - distance, 0.0, 1.0);
}

fn modulo(value: i32, period: i32) -> i32 {
    return ((value % period) + period) % period;
}

@fragment
fn fragment(in: Fragment) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(in.position.xy));
    let kind = in.info.x;
    if kind == COLOR {
        let texel = textureLoad(colors, pixel + in.anchor, i32(in.info.y), 0);
        return vec4(texel.rgb * texel.a, texel.a);
    }
    var coverage = 1.0;
    let along = pixel.x - in.anchor.x;
    switch kind {
        case MASK: {
            let mask = textureLoad(masks, pixel + in.anchor, i32(in.info.y), 0).r;
            coverage = corrected(mask, in.color.rgb, in.under.rgb);
        }
        case DOTTED: {
            let thickness = i32(in.info.y);
            coverage = f32(modulo(along, 2 * thickness) < thickness);
        }
        case DASHED: {
            let cell = max(i32(frame.cell_width), 1);
            coverage = f32(modulo(along, cell) < (cell + 1) / 2);
        }
        case CURLY: {
            let at = vec2<f32>(pixel - in.anchor) + 0.5;
            let line = curl(at, f32(in.info.y), f32(in.info.z));
            coverage = corrected(line, in.color.rgb, in.under.rgb);
        }
        default: {}
    }
    let alpha = in.color.a * coverage;
    return vec4(in.color.rgb * alpha, alpha);
}

// A finished surface, drawn with its opacity.
@group(1) @binding(0) var layer: texture_2d<f32>;

@fragment
fn composite(in: Fragment) -> @location(0) vec4<f32> {
    return textureLoad(layer, vec2<i32>(floor(in.position.xy)), 0) * bitcast<f32>(in.info.w);
}
