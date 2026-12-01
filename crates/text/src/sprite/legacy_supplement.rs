//! Geometric glyphs in Symbols for Legacy Computing Supplement.

use super::{
    block::mosaic,
    box_drawing,
    legacy::ellipse,
    legacy_data::OCTANTS,
    mask::{Mask, centered, split},
};

pub(super) fn draw(mask: &mut Mask, cp: u32) {
    match cp {
        0x1CC1B..=0x1CC1E | 0x1CE16..=0x1CE19 => offset_lines(mask, cp),
        0x1CC21..=0x1CC2F => mosaic(
            mask,
            2,
            2,
            u16::try_from(cp - 0x1CC20).unwrap_or_default(),
            gap(mask),
        ),
        0x1CC30..=0x1CC3F => circle_tiles(mask, cp),
        0x1CD00..=0x1CDE5 => mosaic(mask, 2, 4, OCTANTS[(cp - 0x1CD00) as usize], 0),
        0x1CE00 | 0x1CE01 => split_circle(mask, cp == 0x1CE00),
        0x1CE0B | 0x1CE0C => {
            let [w, h] = mask.dimensions();
            let x = if cp == 0x1CE0B { w } else { 0.0 };
            ellipse(mask, [x, h / 2.0], [w, h / 2.0], false);
        }
        0x1CE51..=0x1CE8F => mosaic(
            mask,
            2,
            3,
            u16::try_from(cp - 0x1CE50).unwrap_or_default(),
            gap(mask),
        ),
        _ => quarter_grid(mask, cp),
    }
}

fn gap(mask: &Mask) -> u32 {
    (mask.size.width / 12).max(1)
}

fn offset_lines(mask: &mut Mask, cp: u32) {
    let [w, h] = [mask.size.width, mask.size.height];
    let [tx, ty] = [mask.thickness.min(w), mask.thickness.min(h)];
    let [x_center, y_center] = [centered(w, tx), centered(h, ty)];
    match cp {
        0x1CC1B | 0x1CC1C => {
            box_drawing::arms(mask, [0, 1, 0, 1]);
            let y = if cp == 0x1CC1B {
                [0, y_center[1]]
            } else {
                [y_center[0], h]
            };
            mask.rect([w - tx, w], y, 255);
        }
        0x1CC1D | 0x1CC1E => {
            let top = cp == 0x1CC1D;
            mask.rect([0, w], if top { [0, ty] } else { [h - ty, h] }, 255);
            mask.rect(
                [0, tx],
                if top {
                    [0, y_center[1]]
                } else {
                    [y_center[0], h]
                },
                255,
            );
        }
        _ => {
            box_drawing::arms(mask, [1, 0, 1, 0]);
            let x = if cp < 0x1CE18 {
                [x_center[0], w]
            } else {
                [0, x_center[1]]
            };
            let y = if cp & 1 == 0 { [0, ty] } else { [h - ty, h] };
            mask.rect(x, y, 255);
        }
    }
}

fn circle_tiles(mask: &mut Mask, cp: u32) {
    let [w, h] = mask.dimensions();
    let [x, y] = match cp {
        // The middle four characters are from a 2×2 ellipse. The outer twelve are from a 4×4 one.
        0x1CC35 => [0.0, 0.0],
        0x1CC36 => [1.0, 0.0],
        0x1CC39 => [0.0, 1.0],
        0x1CC3A => [1.0, 1.0],
        _ => {
            let tile = cp - 0x1CC30;
            let tx = f64::from(tile % 4);
            let ty = f64::from(tile / 4);
            ellipse(
                mask,
                [(2.0 - tx) * w, (2.0 - ty) * h],
                [2.0 * w, 2.0 * h],
                false,
            );
            return;
        }
    };
    ellipse(mask, [(1.0 - x) * w, (1.0 - y) * h], [w, h], false);
}

fn split_circle(mask: &mut Mask, horizontal: bool) {
    let [w, h] = mask.dimensions();
    let r = w.min(h) / 2.0;
    let [first, second] = if horizontal {
        [[0.0, h / 2.0], [w, h / 2.0]]
    } else {
        [[w / 2.0, 0.0], [w / 2.0, h]]
    };
    ellipse(mask, first, [r, r], false);
    ellipse(mask, second, [r, r], false);
}

fn quarter_grid(mask: &mut Mask, cp: u32) {
    const RECTS: [[u32; 4]; 16] = [
        [2, 4, 3, 4],
        [1, 4, 3, 4],
        [0, 3, 3, 4],
        [0, 2, 3, 4],
        [0, 1, 2, 4],
        [0, 1, 1, 4],
        [0, 1, 0, 3],
        [0, 1, 0, 2],
        [0, 2, 0, 1],
        [0, 3, 0, 1],
        [1, 4, 0, 1],
        [2, 4, 0, 1],
        [3, 4, 0, 2],
        [3, 4, 0, 3],
        [3, 4, 1, 4],
        [3, 4, 2, 4],
    ];
    if cp < 0x1CEA0 {
        mosaic(mask, 4, 4, 1 << (cp - 0x1CE90), 0);
        return;
    }
    let [x0, x1, y0, y1] = RECTS[(cp - 0x1CEA0) as usize];
    let x = [x0, x1].map(|n| split(mask.size.width, n, 4));
    let y = [y0, y1].map(|n| split(mask.size.height, n, 4));
    mask.rect(x, y, 255);
}
