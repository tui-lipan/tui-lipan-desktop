use super::mask::Mask;

pub(super) type Point = [f64; 2];

pub(super) fn draw(mask: &mut Mask, cp: u32) {
    let (corner, outline) = match cp {
        0x25E2..=0x25E5 => ([3, 2, 0, 1][(cp - 0x25E2) as usize], false),
        0x25FF => (3, true),
        _ => (cp - 0x25F8, true),
    };
    corner_triangle(mask, corner, outline, 255);
}

/// Corners are top-left, top-right, bottom-left, bottom-right in row-major order.
pub(super) fn corner_triangle(mask: &mut Mask, corner: u32, outline: bool, shade: u8) {
    let [w, h] = mask.dimensions();
    let line_scale = w.hypot(h);
    let thickness = f64::from(mask.thickness);
    mask.sample_shade(shade, |x, y| {
        let x = if corner & 1 == 0 { x } else { w - x };
        let y = if corner & 2 == 0 { y } else { h - y };
        let inside = (w * h - x * h - y * w) / line_scale;
        inside >= 0.0 && (!outline || x < thickness || y < thickness || inside < thickness)
    });
}

/// Squared distance to a segment with round ends. Adjacent segments share the same end disk.
pub(super) fn segment_distance_squared([x, y]: Point, [ax, ay]: Point, [bx, by]: Point) -> f64 {
    let dx = bx - ax;
    let dy = by - ay;
    let length_squared = dx * dx + dy * dy;
    let t = if length_squared == 0.0 {
        0.0
    } else {
        (((x - ax) * dx + (y - ay) * dy) / length_squared).clamp(0.0, 1.0)
    };
    let x = x - (ax + dx * t);
    let y = y - (ay + dy * t);
    x * x + y * y
}
