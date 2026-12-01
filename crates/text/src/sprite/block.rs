use super::mask::{Mask, split};

pub(super) fn draw(mask: &mut Mask, cp: u32) {
    let w = mask.size.width;
    let h = mask.size.height;
    match cp {
        0x2580 => mask.rect([0, w], [0, split(h, 1, 2)], 255),
        0x2581..=0x2588 => mask.rect([0, w], [split(h, 0x2588 - cp, 8), h], 255),
        0x2589..=0x258F => mask.rect([0, split(w, 0x2590 - cp, 8)], [0, h], 255),
        0x2590 => mask.rect([split(w, 1, 2), w], [0, h], 255),
        0x2591..=0x2593 => {
            let shade = [64, 128, 192][(cp - 0x2591) as usize];
            mask.rect([0, w], [0, h], shade);
        }
        0x2594 => mask.rect([0, w], [0, split(h, 1, 8)], 255),
        0x2595 => mask.rect([split(w, 7, 8), w], [0, h], 255),
        _ => {
            let bits = [4, 8, 1, 13, 9, 7, 11, 2, 6, 14][(cp - 0x2596) as usize];
            mosaic(mask, 2, 2, bits, 0);
        }
    }
}

/// Draw a row-major bit pattern. Separated tiles leave a margin around each tile.
pub(super) fn mosaic(mask: &mut Mask, columns: u32, rows: u32, bits: u16, gap: u32) {
    for index in 0..columns * rows {
        if bits & (1 << index) != 0 {
            let x = tile(mask.size.width, index % columns, columns, gap);
            let y = tile(mask.size.height, index / columns, rows, gap);
            mask.rect(x, y, 255);
        }
    }
}

fn tile(length: u32, index: u32, count: u32, gap: u32) -> [u32; 2] {
    let end = split(length, index + 1, count);
    let start = split(length, index, count);
    let inset = gap.min((end - start).saturating_sub(1) / 2);
    [start + inset, end - inset]
}
