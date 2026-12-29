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
const SHADOW: u32 = 6u;
const ROUNDED: u32 = 7u;
const PANEL_EDGE: u32 = 8u;

const TAU: f32 = 6.283185307;
const SQRT_2: f32 = 1.414213562;
const SQRT_2PI: f32 = 2.506628275;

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

fn rounded_box_sdf(p: vec2<f32>, half_size: vec2<f32>, radius: f32) -> f32 {
    let r = min(radius, min(half_size.x, half_size.y));
    let q = abs(p) - (half_size - vec2(r));
    return length(max(q, vec2(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

fn erf_approx(x: vec2<f32>) -> vec2<f32> {
    let s = sign(x);
    let a = abs(x);
    var t = 1.0 + (0.278393 + (0.230389 + 0.078108 * (a * a)) * a) * a;
    t *= t;
    return s - s / (t * t);
}

fn rounded_box_shadow_x(x: f32, y: f32, sigma: f32, corner: f32, half_size: vec2<f32>) -> f32 {
    let delta = min(half_size.y - corner - abs(y), 0.0);
    let curved = half_size.x - corner + sqrt(max(0.0, corner * corner - delta * delta));
    let integral = 0.5 + 0.5 * erf_approx(vec2(x + curved, x - curved) / (sigma * SQRT_2));
    return integral.x - integral.y;
}

fn rounded_box_shadow(
    lower: vec2<f32>,
    upper: vec2<f32>,
    point: vec2<f32>,
    sigma: f32,
    radius: f32,
) -> f32 {
    let center = (lower + upper) * 0.5;
    let half_size = (upper - lower) * 0.5;
    let p = point - center;
    let corner = min(radius, min(half_size.x, half_size.y));
    if sigma < 0.5 {
        return clamp(0.5 - rounded_box_sdf(p, half_size, corner), 0.0, 1.0);
    }
    let low = p.y - half_size.y;
    let high = p.y + half_size.y;
    let start = clamp(-3.0 * sigma, low, high);
    let end = clamp(3.0 * sigma, low, high);
    let step = (end - start) / 8.0;
    if step <= 0.0 {
        return 0.0;
    }
    var y = start + step * 0.5;
    var value = 0.0;
    for (var i = 0; i < 8; i++) {
        value += rounded_box_shadow_x(p.x, p.y - y, sigma, corner, half_size)
            * exp(-0.5 * (y * y) / (sigma * sigma)) * step;
        y += step;
    }
    return clamp(value / (sigma * SQRT_2PI), 0.0, 1.0);
}

fn box_coverage(in: Fragment) -> f32 {
    let origin = bitcast<vec2<f32>>(in.anchor);
    let half_size = bitcast<vec2<f32>>(in.info.yz) * 0.5;
    let radius = min(min(half_size.x, half_size.y), f32(in.info.w & 0xffffu) / 16.0);
    let stroke = f32(in.info.w >> 16u) / 16.0;
    let dist = rounded_box_sdf(in.position.xy - origin - half_size, half_size, radius);
    let outer = clamp(0.5 - dist, 0.0, 1.0);
    var coverage = outer;
    if stroke > 0.0 {
        coverage -= clamp(0.5 - dist - stroke, 0.0, 1.0);
    }
    // The layer mask applies the outer coverage at composite time. Store
    // only the fraction inside that contour, also for subpixel strokes.
    if in.info.x == PANEL_EDGE && outer > 0.0 {
        return coverage / outer;
    }
    return coverage;
}

@fragment
fn fragment(in: Fragment) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(in.position.xy));
    let kind = in.info.x;
    if kind == COLOR {
        let texel = textureLoad(colors, pixel + in.anchor, i32(in.info.y), 0);
        return vec4(texel.rgb * texel.a, texel.a) * in.color.a;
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
        case ROUNDED, PANEL_EDGE: {
            coverage = box_coverage(in);
        }
        case SHADOW: {
            let origin = vec2<f32>(in.anchor);
            let size = vec2<f32>(f32(in.info.y & 0xffffu), f32(in.info.y >> 16u));
            let radius = bitcast<f32>(in.info.z);
            let sigma = bitcast<f32>(in.info.w);
            coverage = rounded_box_shadow(origin, origin + size, in.position.xy, sigma, radius);
        }
        default: {}
    }
    let alpha = in.color.a * coverage;
    return vec4(in.color.rgb * alpha, alpha);
}

// Use geometric coverage for background fills, without text contrast correction.
fn fill_coverage(in: Fragment) -> f32 {
    if in.info.x == ROUNDED || in.info.x == PANEL_EDGE {
        return box_coverage(in);
    }
    let pixel = vec2<i32>(floor(in.position.xy));
    return textureLoad(masks, pixel + in.anchor, i32(in.info.y), 0).r;
}

@fragment
fn replace_fill(in: Fragment) -> @location(0) vec4<f32> {
    let coverage = fill_coverage(in);
    return vec4(in.color.rgb * in.color.a * coverage, coverage);
}

@fragment
fn mark_fill_mask(in: Fragment) -> @location(0) f32 {
    return fill_coverage(in);
}

// A finished surface, drawn with its opacity and optional rounded-rectangle clip.
@group(1) @binding(0) var layer: texture_2d<f32>;
@group(2) @binding(0) var layer_coverage: texture_2d<f32>;

@fragment
fn mark_coverage(in: Fragment) -> @location(0) f32 {
    return 1.0;
}

fn layer_mask(position: vec2<f32>, anchor: vec2<i32>, info: vec4<u32>) -> f32 {
    let radius = bitcast<f32>(info.z);
    if radius > 0.0 {
        let origin = vec2<f32>(anchor);
        let size = vec2<f32>(f32(info.x), f32(info.y));
        let half_size = size * 0.5;
        let dist = rounded_box_sdf(position - (origin + half_size), half_size, radius);
        return clamp(0.5 - dist, 0.0, 1.0);
    }
    return 1.0;
}

@fragment
fn composite(in: Fragment) -> @location(0) vec4<f32> {
    let texel = textureLoad(layer, vec2<i32>(floor(in.position.xy)), 0);
    let opacity = bitcast<f32>(in.info.w);
    return texel * (opacity * layer_mask(in.position.xy, in.anchor, in.info));
}

// Attenuates target pixels under a layered surface on translucent windows before `composite` adds
// the layer, so covered cells replace target alpha instead of double-blending it.
@fragment
fn composite_punch(in: Fragment) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(in.position.xy));
    let alpha = textureLoad(layer, pixel, 0).a;
    let replaces = textureLoad(layer_coverage, pixel, 0).r;
    let opacity = bitcast<f32>(in.info.w);
    // Pixels without a replacement background use ordinary source-over blending.
    let coverage = max(replaces, alpha);
    return vec4(
        0.0,
        0.0,
        0.0,
        coverage * opacity * layer_mask(in.position.xy, in.anchor, in.info),
    );
}
