use super::mask::{Mask, centered, split};

pub(super) fn draw(mask: &mut Mask, cp: u32) {
    // Unicode numbers the first three dots down each column, then the two bottom dots.
    const DOTS: [[u32; 2]; 8] = [
        [0, 0],
        [0, 1],
        [0, 2],
        [1, 0],
        [1, 1],
        [1, 2],
        [0, 3],
        [1, 3],
    ];
    let side = (mask.size.width / 4).min(mask.size.height / 8).max(1);
    for (bit, [column, row]) in DOTS.into_iter().enumerate() {
        if cp & (1 << bit) != 0 {
            let x = dot(mask.size.width, column, 2, side);
            let y = dot(mask.size.height, row, 4, side);
            mask.rect(x, y, 255);
        }
    }
}

fn dot(length: u32, index: u32, count: u32, side: u32) -> [u32; 2] {
    let start = split(length, index, count);
    let end = split(length, index + 1, count);
    // When the cell is smaller than the dot grid, nearby dots can share a pixel.
    centered((end - start).max(1), side).map(|p| start.min(length - 1) + p)
}
