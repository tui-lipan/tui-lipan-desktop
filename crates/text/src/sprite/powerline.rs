//! Geometric separators. Powerline's other private-use characters are font icons.

use super::{box_drawing, geometry, mask::Mask};

pub(super) fn draw(mask: &mut Mask, cp: u32) {
    match cp {
        0xE0B0..=0xE0B3 => arrow(mask, cp & 2 != 0, cp & 1 != 0),
        0xE0B4..=0xE0B7 => cap(mask, cp & 2 != 0, cp & 1 != 0),
        0xE0B8 | 0xE0BA | 0xE0BC | 0xE0BE => {
            let corner = [2, 3, 0, 1][((cp - 0xE0B8) / 2) as usize];
            geometry::corner_triangle(mask, corner, false, 255);
        }
        0xE0B9 | 0xE0BF => box_drawing::diagonal(mask, 0x2572),
        0xE0BB | 0xE0BD => box_drawing::diagonal(mask, 0x2571),
        _ => trapezoids(mask, cp == 0xE0D4),
    }
}

fn arrow(mask: &mut Mask, flip: bool, outline: bool) {
    let [w, h] = mask.dimensions();
    let half = h / 2.0;
    let t = f64::from(mask.thickness) * w.hypot(half) / 2.0;
    mask.sample(|x, y| {
        let x = if flip { w - x } else { x };
        let distance = half * (w - x) - w * (y - half).abs();
        if outline {
            distance.abs() <= t
        } else {
            distance >= 0.0
        }
    });
}

fn cap(mask: &mut Mask, flip: bool, outline: bool) {
    let [w, h] = mask.dimensions();
    let radius = w.min(h / 2.0);
    let thickness = f64::from(mask.thickness);
    mask.sample(|x, y| {
        let x = if flip { w - x } else { x };
        let dy = ((y - h / 2.0).abs() - (h / 2.0 - radius)).max(0.0);
        let distance = x.hypot(dy);
        distance <= radius && (!outline || distance >= radius - thickness)
    });
}

fn trapezoids(mask: &mut Mask, flip: bool) {
    let [w, h] = mask.dimensions();
    let t = f64::from(mask.thickness);
    mask.sample(|x, y| {
        let x = if flip { w - x } else { x };
        (y - h / 2.0).abs() >= t / 2.0 + (h - t).max(0.0) * (x / w - 0.5).max(0.0)
    });
}
