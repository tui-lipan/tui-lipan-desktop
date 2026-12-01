use super::mask::Mask;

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
    let pitch = (length / count).max(1);
    let margin = length.saturating_sub(side + (count - 1) * pitch) / 2;
    // When the cell is smaller than the dot grid, nearby dots can share a pixel.
    let start = (margin + index * pitch).min(length - side);
    [start, start + side]
}
