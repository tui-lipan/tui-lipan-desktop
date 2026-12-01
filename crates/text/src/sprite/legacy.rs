//! Symbols for Legacy Computing. Cell fractions and diagonal endpoints follow the Unicode names.

use super::{
    block::mosaic,
    box_drawing,
    geometry::{self, Point, segment_distance_squared},
    legacy_data::{CUTS, DIAGONALS, SEXTANTS},
    mask::{Mask, split},
};

pub(super) fn draw(mask: &mut Mask, cp: u32) {
    match cp {
        0x1FB00..=0x1FB3B => mosaic(mask, 2, 3, SEXTANTS[(cp - 0x1FB00) as usize], 0),
        0x1FB3C..=0x1FB67 => diagonal_block(mask, CUTS[(cp - 0x1FB3C) as usize]),
        0x1FB68..=0x1FB6F | 0x1FB9A..=0x1FB9F => triangles(mask, cp),
        0x1FB70..=0x1FB8B | 0x1FB97 => fractions(mask, cp),
        0x1FB8C..=0x1FB92 | 0x1FB94..=0x1FB96 | 0x1FB98..=0x1FB99 => shades(mask, cp),
        0x1FBA0..=0x1FBAE | 0x1FBBD..=0x1FBBF | 0x1FBD0..=0x1FBDF => diagonals(mask, cp),
        0x1FBAF => box_drawing::arms(mask, [2, 1, 2, 1]),
        0x1FBCE | 0x1FBCF => mosaic(mask, 3, 1, if cp == 0x1FBCE { 3 } else { 1 }, 0),
        _ => circles_and_quarters(mask, cp),
    }
}

fn diagonal_block(mask: &mut Mask, [start, end, corner]: [usize; 3]) {
    const ENDPOINTS: [[u32; 2]; 10] = [
        [0, 0],
        [1, 0],
        [2, 0],
        [0, 1],
        [2, 1],
        [0, 2],
        [2, 2],
        [0, 3],
        [1, 3],
        [2, 3],
    ];
    let [w, h] = mask.dimensions();
    let point = |[x, y]: [u32; 2]| {
        [
            f64::from(split(mask.size.width, x, 2)),
            f64::from(split(mask.size.height, y, 3)),
        ]
    };
    let mut a = point(ENDPOINTS[start]);
    let mut b = point(ENDPOINTS[end]);
    let corner = [[0.0, 0.0], [w, 0.0], [0.0, h], [w, h]][corner];
    // On a very small grid the two ends of a cut can collapse against the selected corner.
    // In that case retain the geometric cut at subpixel resolution.
    if cross(a, b, corner) == 0.0 {
        let fractional = |[x, y]: [u32; 2]| [w * f64::from(x) / 2.0, h * f64::from(y) / 3.0];
        a = fractional(ENDPOINTS[start]);
        b = fractional(ENDPOINTS[end]);
    }
    let side = cross(a, b, corner) > 0.0;
    mask.sample(|x, y| (cross(a, b, [x, y]) > 0.0) == side);
}

fn cross([ax, ay]: Point, [bx, by]: Point, [x, y]: Point) -> f64 {
    (bx - ax) * (y - ay) - (by - ay) * (x - ax)
}

fn triangles(mask: &mut Mask, cp: u32) {
    // Triangle sectors are top, right, bottom, left. Consecutive sectors share their diagonals.
    let bits = match cp {
        0x1FB68..=0x1FB6B => 15 ^ [8, 1, 2, 4][(cp - 0x1FB68) as usize],
        0x1FB6C..=0x1FB6F => [8, 1, 2, 4][(cp - 0x1FB6C) as usize],
        0x1FB9A => 5,
        0x1FB9B => 10,
        _ => {
            geometry::corner_triangle(mask, [0, 1, 3, 2][(cp - 0x1FB9C) as usize], false, 128);
            return;
        }
    };
    let [w, h] = mask.dimensions();
    mask.sample(|x, y| {
        let x = x / w - 0.5;
        let y = y / h - 0.5;
        let sector = if x.abs() >= y.abs() {
            if x < 0.0 { 8 } else { 2 }
        } else if y < 0.0 {
            1
        } else {
            4
        };
        bits & sector != 0
    });
}

fn fractions(mask: &mut Mask, cp: u32) {
    match cp {
        0x1FB70..=0x1FB75 => mosaic(mask, 8, 1, 2 << (cp - 0x1FB70), 0),
        0x1FB76..=0x1FB7B => mosaic(mask, 1, 8, 2 << (cp - 0x1FB76), 0),
        0x1FB7C..=0x1FB80 => {
            let [vertical, horizontal] =
                [[1, 128], [1, 1], [128, 1], [128, 128], [0, 129]][(cp - 0x1FB7C) as usize];
            mosaic(mask, 8, 1, vertical, 0);
            mosaic(mask, 1, 8, horizontal, 0);
        }
        0x1FB81 => mosaic(mask, 1, 8, 0b1001_0101, 0),
        0x1FB82..=0x1FB86 => {
            let eighths = [2, 3, 5, 6, 7][(cp - 0x1FB82) as usize];
            mosaic(mask, 1, 8, (1 << eighths) - 1, 0);
        }
        0x1FB87..=0x1FB8B => {
            let eighths = [2, 3, 5, 6, 7][(cp - 0x1FB87) as usize];
            mosaic(mask, 8, 1, 256 - (1 << (8 - eighths)), 0);
        }
        _ => mosaic(mask, 1, 4, 0b1010, 0),
    }
}

fn shades(mask: &mut Mask, cp: u32) {
    let [w, h] = [mask.size.width, mask.size.height];
    let [mx, my] = [split(w, 1, 2), split(h, 1, 2)];
    match cp {
        0x1FB8C => mask.rect([0, mx], [0, h], 128),
        0x1FB8D => mask.rect([mx, w], [0, h], 128),
        0x1FB8E => mask.rect([0, w], [0, my], 128),
        0x1FB8F => mask.rect([0, w], [my, h], 128),
        0x1FB90 => mask.rect([0, w], [0, h], 128),
        0x1FB91..=0x1FB94 => {
            mask.rect([0, w], [0, h], 128);
            match cp {
                0x1FB91 => mask.rect([0, w], [0, my], 255),
                0x1FB92 => mask.rect([0, w], [my, h], 255),
                _ => mask.rect([mx, w], [0, h], 255),
            }
        }
        0x1FB95..=0x1FB96 => checkerboard(mask, cp == 0x1FB96),
        _ => striped_diagonal(mask, cp == 0x1FB99),
    }
}

fn checkerboard(mask: &mut Mask, inverse: bool) {
    let [w, h] = [mask.size.width, mask.size.height];
    // Use even grid dimensions so the next copy preserves the checkerboard phase.
    let columns = 4;
    let rows = split(h, 2, w).clamp(1, (h / 2).max(1)) * 2;
    for y in 0..rows {
        for x in 0..columns {
            if ((x + y) % 2 == 0) != inverse {
                mask.rect(
                    [split(w, x, columns), split(w, x + 1, columns)],
                    [split(h, y, rows), split(h, y + 1, rows)],
                    255,
                );
            }
        }
    }
}

fn striped_diagonal(mask: &mut Mask, rising: bool) {
    let [w, h] = mask.dimensions();
    let count = (mask.size.width / mask.thickness.saturating_mul(2)).max(1);
    let stride = w / f64::from(count);
    let half_band = f64::from(mask.thickness) * w.hypot(h) / (2.0 * h);
    mask.sample(|x, y| {
        let x = if rising { w - x } else { x };
        let phase = (x - y * w / h + stride / 2.0).rem_euclid(stride);
        (phase - stride / 2.0).abs() <= half_band.min(stride / 2.0)
    });
}

fn diagonals(mask: &mut Mask, cp: u32) {
    const DIAMOND: [[usize; 2]; 4] = [[1, 3], [1, 5], [7, 3], [7, 5]];
    const COMBINATIONS: [u8; 15] = [1, 2, 4, 8, 5, 10, 12, 3, 9, 6, 14, 13, 11, 7, 15];
    match cp {
        0x1FBBD => box_drawing::diagonal(mask, 0x2573),
        0x1FBBE => stroke(mask, &DIAMOND[3..]),
        0x1FBBF => stroke(mask, &DIAMOND),
        0x1FBD0..=0x1FBDF => {
            let [a, b, c] = DIAGONALS[(cp - 0x1FBD0) as usize];
            let edges = [[a, b], [b, c]];
            stroke(mask, if b == c { &edges[..1] } else { &edges });
        }
        _ => {
            let bits = COMBINATIONS[(cp - 0x1FBA0) as usize];
            let mut selected = [[0, 0]; 4];
            let mut count = 0;
            for (index, edge) in DIAMOND.into_iter().enumerate() {
                if bits & (1 << index) != 0 {
                    selected[count] = edge;
                    count += 1;
                }
            }
            stroke(mask, &selected[..count]);
        }
    }
    if (0x1FBBD..=0x1FBBF).contains(&cp) {
        for pixel in &mut mask.pixels {
            *pixel = 255 - *pixel;
        }
    }
}

fn stroke(mask: &mut Mask, edges: &[[usize; 2]]) {
    let [w, h] = mask.dimensions();
    let [cx, cy] = mask.center();
    let grid = |i| [[0.0, cx, w][i % 3], [0.0, cy, h][i / 3]];
    let half = f64::from(mask.thickness) / 2.0;
    let mut segments = [[[0.0, 0.0]; 2]; 4];
    for (segment, edge) in segments.iter_mut().zip(edges) {
        *segment = edge.map(grid);
    }
    mask.sample(|x, y| {
        segments[..edges.len()]
            .iter()
            .any(|&[a, b]| segment_distance_squared([x, y], a, b) <= half * half)
    });
}

fn circles_and_quarters(mask: &mut Mask, cp: u32) {
    const SIDES: [[u8; 2]; 4] = [[1, 0], [2, 1], [1, 2], [0, 1]];
    let center = match cp {
        0x1FBE0..=0x1FBE3 => SIDES[(cp - 0x1FBE0) as usize],
        0x1FBE4..=0x1FBE7 => {
            let [w, h] = [mask.size.width, mask.size.height];
            let [x, y] = [[1, 0], [1, 2], [0, 1], [2, 1]][(cp - 0x1FBE4) as usize];
            mask.rect(
                [split(w, x, 4), split(w, x + 2, 4)],
                [split(h, y, 4), split(h, y + 2, 4)],
                255,
            );
            return;
        }
        0x1FBE8..=0x1FBEB => SIDES[(cp - 0x1FBE8) as usize],
        _ => [[2, 0], [0, 2], [2, 2], [0, 0]][(cp - 0x1FBEC) as usize],
    };
    let [w, h] = mask.dimensions();
    let [x, y] = center.map(f64::from);
    let radius = w.min(h) / 2.0;
    ellipse(mask, [w * x / 2.0, h * y / 2.0], [radius; 2], cp >= 0x1FBE8);
}

/// Paint a filled or outlined ellipse, clipped by the mask.
pub(super) fn ellipse(mask: &mut Mask, [cx, cy]: Point, [rx, ry]: Point, filled: bool) {
    let t = f64::from(mask.thickness);
    mask.sample(|x, y| {
        let [dx, dy] = [x - cx, y - cy];
        inside_ellipse(dx, dy, rx, ry) && (filled || !inside_ellipse(dx, dy, rx - t, ry - t))
    });
}

fn inside_ellipse(x: f64, y: f64, rx: f64, ry: f64) -> bool {
    rx > 0.0 && ry > 0.0 && (x / rx).powi(2) + (y / ry).powi(2) <= 1.0
}
