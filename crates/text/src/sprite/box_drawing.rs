use super::mask::{Mask, centered};

/// Up, right, down, left (high bits first). Weight 1 is light, 2 heavy and 3 double.
/// From tui-lipan's capture/png/boxdraw.rs (MPL-2.0), generated from the Unicode names. Zero marks dashes, arcs and diagonals.
const ARMS: [u8; 128] = [
    0x11, 0x22, 0x44, 0x88, 0, 0, 0, 0, 0, 0, 0, 0, 0x14, 0x24, 0x18, 0x28, 0x05, 0x06, 0x09, 0x0A,
    0x50, 0x60, 0x90, 0xA0, 0x41, 0x42, 0x81, 0x82, 0x54, 0x64, 0x94, 0x58, 0x98, 0xA4, 0x68, 0xA8,
    0x45, 0x46, 0x85, 0x49, 0x89, 0x86, 0x4A, 0x8A, 0x15, 0x16, 0x25, 0x26, 0x19, 0x1A, 0x29, 0x2A,
    0x51, 0x52, 0x61, 0x62, 0x91, 0x92, 0xA1, 0xA2, 0x55, 0x56, 0x65, 0x66, 0x95, 0x59, 0x99, 0x96,
    0xA5, 0x5A, 0x69, 0xA6, 0x6A, 0x9A, 0xA9, 0xAA, 0, 0, 0, 0, 0x33, 0xCC, 0x34, 0x1C, 0x3C, 0x07,
    0x0D, 0x0F, 0x70, 0xD0, 0xF0, 0x43, 0xC1, 0xC3, 0x74, 0xDC, 0xFC, 0x47, 0xCD, 0xCF, 0x37, 0x1D,
    0x3F, 0x73, 0xD1, 0xF3, 0x77, 0xDD, 0xFF, 0, 0, 0, 0, 0, 0, 0, 0x01, 0x40, 0x10, 0x04, 0x02,
    0x80, 0x20, 0x08, 0x21, 0x48, 0x12, 0x84,
];

pub(super) fn draw(mask: &mut Mask, cp: u32) {
    match cp {
        0x2504..=0x250B | 0x254C..=0x254F => dashes(mask, cp),
        0x256D..=0x2570 => {
            let [right, down] = [[true, true], [false, true], [false, false], [true, false]]
                [(cp - 0x256D) as usize];
            arc(mask, right, down);
        }
        0x2571..=0x2573 => diagonal(mask, cp),
        _ => {
            let bits = ARMS[(cp - 0x2500) as usize];
            arms(mask, [bits >> 6, bits >> 4 & 3, bits >> 2 & 3, bits & 3]);
        }
    }
}

pub(super) fn arms(mask: &mut Mask, weights: [u8; 4]) {
    let [up, right, down, left] = weights;
    ray(mask, false, false, [up, down], [left, right]);
    ray(mask, false, true, [down, up], [left, right]);
    ray(mask, true, false, [left, right], [up, down]);
    ray(mask, true, true, [right, left], [up, down]);
}

struct Bands {
    light: [u32; 2],
    heavy: [u32; 2],
    rails: [[u32; 2]; 2],
}

impl Bands {
    fn new(length: u32, thickness: u32) -> Self {
        let light = centered(length, thickness);
        let heavy = centered(length, thickness.saturating_mul(2));
        let rail = (length / 3).min(thickness);
        let [start, end] = centered(length, 3 * rail);
        let rails = if rail == 0 {
            [light; 2]
        } else {
            [[start, start + rail], [end - rail, end]]
        };
        Self {
            light,
            heavy,
            rails,
        }
    }

    fn extent(&self, weight: u8) -> [u32; 2] {
        match weight {
            2 => self.heavy,
            3 => [self.rails[0][0], self.rails[1][1]],
            _ => self.light,
        }
    }
}

fn ray(
    mask: &mut Mask,
    horizontal: bool,
    far: bool,
    [weight, opposite]: [u8; 2],
    crossing: [u8; 2],
) {
    if weight == 0 {
        return;
    }
    let [along, across] = axes(mask, horizontal);
    let longitudinal = Bands::new(along, mask.thickness);
    let lateral = Bands::new(across, mask.thickness);
    let [a, b] = crossing.map(|weight| longitudinal.extent(weight));
    let full = [a[0].min(b[0]), a[1].max(b[1])];
    if weight == 3 {
        for (lane, cross_weight) in crossing.into_iter().enumerate() {
            // Where two double arms meet, the lanes bend around a clear center.
            let limits = if cross_weight == 3 {
                longitudinal.rails[usize::from(far)]
            } else {
                full
            };
            let run = edge_to(along, limits, far);
            line_rect(mask, horizontal, run, lateral.rails[lane]);
        }
    } else {
        // A branch off a double line starts at the nearer rail. It does not cross the gap.
        let limits = if crossing == [3, 3] && opposite == 0 {
            longitudinal.rails[usize::from(far)]
        } else {
            full
        };
        let run = edge_to(along, limits, far);
        line_rect(mask, horizontal, run, lateral.extent(weight));
    }
}

fn edge_to(length: u32, limits: [u32; 2], far: bool) -> [u32; 2] {
    if far {
        [limits[0], length]
    } else {
        [0, limits[1]]
    }
}

fn axes(mask: &Mask, horizontal: bool) -> [u32; 2] {
    let [width, height] = [mask.size.width, mask.size.height];
    if horizontal {
        [width, height]
    } else {
        [height, width]
    }
}

fn line_rect(mask: &mut Mask, horizontal: bool, along: [u32; 2], across: [u32; 2]) {
    if horizontal {
        mask.rect(along, across, 255);
    } else {
        mask.rect(across, along, 255);
    }
}

fn dashes(mask: &mut Mask, cp: u32) {
    let count = match cp {
        0x2504..=0x2507 => 3,
        0x2508..=0x250B => 4,
        _ => 2,
    };
    let horizontal = cp & 2 == 0;
    let [along, across] = axes(mask, horizontal);
    let band = centered(across, mask.thickness.saturating_mul(1 + cp % 2));
    if along < count * 2 {
        line_rect(mask, horizontal, [0, along], band);
        return;
    }
    let gap = (along / (count * 3)).max(1);
    let ink = along - count * gap;
    // The two boundary gaps add up to exactly one interior gap.
    for index in 0..count {
        let start = gap / 2 + index * gap + super::mask::split(ink, index, count);
        let end = start + super::mask::split(ink, index + 1, count)
            - super::mask::split(ink, index, count);
        line_rect(mask, horizontal, [start, end], band);
    }
}

/// Lines between opposite corners, half a pixel longer at each end along their steeper axis.
pub(super) fn diagonal(mask: &mut Mask, cp: u32) {
    let [w, h] = mask.dimensions();
    let length = w.hypot(h);
    let half = f64::from(mask.thickness) / 2.0;
    let extra = 0.5 * length / w.max(h);
    let on_line = |x: f64, y: f64| {
        let along = (x * w + y * h) / length;
        let across = (x * h - y * w) / length;
        across.abs() <= half && (-extra..=length + extra).contains(&along)
    };
    mask.sample(|x, y| {
        let rising = cp != 0x2572 && on_line(w - x, y);
        let falling = cp != 0x2571 && on_line(x, y);
        rising || falling
    });
}

pub(super) fn arc(mask: &mut Mask, right: bool, down: bool) {
    let [w, h] = mask.dimensions();
    let [cx, cy] = mask.center();
    let radius = (if right { w - cx } else { cx }).min(if down { h - cy } else { cy }) - 1.0;
    if radius <= 0.0 {
        let horizontal = if right { [0, 1, 0, 0] } else { [0, 0, 0, 1] };
        let [_, r, _, l] = horizontal;
        arms(mask, [u8::from(!down), r, u8::from(down), l]);
        return;
    }
    let x_stroke = f64::from(mask.thickness.min(mask.size.width)) / 2.0;
    let y_stroke = f64::from(mask.thickness.min(mask.size.height)) / 2.0;
    mask.sample(|x, y| {
        let x = if right { x - cx } else { cx - x };
        let y = if down { y - cy } else { cy - y };
        if x >= radius {
            return y.abs() <= y_stroke;
        }
        if y >= radius {
            return x.abs() <= x_stroke;
        }
        let distance = (radius - x).hypot(radius - y);
        (distance - radius).abs() <= x_stroke.min(y_stroke)
    });
}
