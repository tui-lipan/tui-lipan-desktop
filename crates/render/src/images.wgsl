// Draws parts of images. Every pixel is derived from its window position, so clipping a quad never
// changes what it draws. Filtering is done here, on premultiplied texels, so that transparent texels
// lend no color to their neighbors. A recolor applies to each texel before it is filtered.

struct Frame {
    size: vec2<f32>,
    cell_width: f32,
    padding: f32,
}

@group(0) @binding(0) var<uniform> frame: Frame;
@group(1) @binding(0) var image: texture_2d<f32>;
// Recolor tables, 256 colors a row: see recolors.rs.
@group(2) @binding(0) var recolors: texture_2d<u32>;

struct Quad {
    @builtin(vertex_index) corner: u32,
    // Left, top, right, bottom: what to draw of the destination.
    @location(0) area: vec4<i32>,
    // Left, top, width and height of where the whole source goes, in window pixels.
    @location(1) dest: vec4<i32>,
    // Left, top, width and height of the source, in texels of the first level.
    @location(2) source: vec4<f32>,
    // The recolor's first row, and 0 for none, 1 for a table of channels or a cube's levels.
    @location(3) recolor: vec2<u32>,
}

struct Fragment {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) dest: vec4<i32>,
    @location(1) @interpolate(flat) source: vec4<f32>,
    @location(2) @interpolate(flat) recolor: vec2<u32>,
}

@vertex
fn vertex(quad: Quad) -> Fragment {
    let right = (quad.corner & 1u) == 1u;
    let bottom = (quad.corner & 2u) == 2u;
    let x = f32(select(quad.area.x, quad.area.z, right));
    let y = f32(select(quad.area.y, quad.area.w, bottom));
    var out: Fragment;
    out.position = vec4(x / frame.size.x * 2.0 - 1.0, 1.0 - y / frame.size.y * 2.0, 0.0, 1.0);
    out.dest = quad.dest;
    out.source = quad.source;
    out.recolor = quad.recolor;
    return out;
}

fn encode(linear: vec3<f32>) -> vec3<u32> {
    let low = linear * 12.92;
    let high = 1.055 * pow(linear, vec3(1.0 / 2.4)) - 0.055;
    let srgb = select(high, low, linear <= vec3(0.0031308));
    return vec3<u32>(round(clamp(srgb, vec3(0.0), vec3(1.0)) * 255.0));
}

fn decode(srgb: vec3<u32>) -> vec3<f32> {
    let value = vec3<f32>(srgb) / 255.0;
    let low = value / 12.92;
    let high = pow((value + 0.055) / 1.055, vec3(2.4));
    return select(high, low, value <= vec3(0.04045));
}

// `color`, linear and not premultiplied, through the recolor `table` names.
fn recolored(color: vec3<f32>, table: vec2<u32>) -> vec3<f32> {
    if table.y == 0u {
        return color;
    }
    let value = encode(color);
    if table.y == 1u {
        let row = i32(table.x);
        let r = textureLoad(recolors, vec2(i32(value.r), row), 0).r;
        let g = textureLoad(recolors, vec2(i32(value.g), row), 0).g;
        let b = textureLoad(recolors, vec2(i32(value.b), row), 0).b;
        return decode(vec3(r, g, b));
    }
    let levels = table.y;
    let level = value * levels / 256u;
    let index = (level.r * levels + level.g) * levels + level.b;
    let at = vec2(i32(index % 256u), i32(table.x + index / 256u));
    return decode(textureLoad(recolors, at, 0).rgb);
}

// A texel of `level`, recolored and premultiplied, kept inside the source so that nothing beside it
// bleeds in.
fn texel(level: i32, at: vec2<i32>, low: vec2<i32>, high: vec2<i32>, table: vec2<u32>) -> vec4<f32> {
    let color = textureLoad(image, clamp(at, low, high), level);
    return vec4(recolored(color.rgb, table) * color.a, color.a);
}

// Bilinear on `level`, at a position in texels of the first level.
fn bilinear(source: vec4<f32>, at: vec2<f32>, level: i32, table: vec2<u32>) -> vec4<f32> {
    let scale = exp2(f32(level));
    let last = vec2<i32>(textureDimensions(image, level)) - 1;
    let low = min(vec2<i32>(floor(source.xy / scale)), last);
    let high = clamp(vec2<i32>(ceil((source.xy + source.zw) / scale)) - 1, low, last);
    let position = at / scale - 0.5;
    let base = vec2<i32>(floor(position));
    let weight = fract(position);
    let top = mix(
        texel(level, base, low, high, table),
        texel(level, base + vec2(1, 0), low, high, table),
        weight.x,
    );
    let bottom = mix(
        texel(level, base + vec2(0, 1), low, high, table),
        texel(level, base + vec2(1, 1), low, high, table),
        weight.x,
    );
    return mix(top, bottom, weight.y);
}

@fragment
fn fragment(in: Fragment) -> @location(0) vec4<f32> {
    let dest = vec4<f32>(in.dest);
    let pixel = floor(in.position.xy) + 0.5;
    let scale = in.source.zw / dest.zw;
    let at = in.source.xy + (pixel - dest.xy) * scale;
    let low = vec2<i32>(floor(in.source.xy));
    let high = vec2<i32>(ceil(in.source.xy + in.source.zw)) - 1;
    // Drawn at its own size: texel for pixel.
    if all(scale == vec2(1.0)) && all(fract(in.source.xy) == vec2(0.0)) {
        return texel(0, vec2<i32>(floor(at)), low, high, in.recolor);
    }
    if all(scale <= vec2(1.0)) {
        return bilinear(in.source, at, 0, in.recolor);
    }
    // Drawn smaller: the average of what the pixel covers. The level that halves the image as
    // often as it fits is at most twice as fine as the pixel; four taps between its texels average
    // the rest. A recolor applies to that level's texels, which are averages themselves.
    let levels = i32(textureNumLevels(image));
    let level = clamp(i32(floor(log2(max(scale.x, scale.y)))), 0, levels - 1);
    let reach = max(scale, vec2(1.0)) / 4.0;
    var sum = vec4(0.0);
    for (var y = -1; y < 2; y += 2) {
        for (var x = -1; x < 2; x += 2) {
            sum += bilinear(in.source, at + vec2(f32(x), f32(y)) * reach, level, in.recolor);
        }
    }
    return sum / 4.0;
}
