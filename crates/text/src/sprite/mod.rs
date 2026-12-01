//! Built-in cell glyphs, rasterized from geometry.

use crate::{CellMetrics, GlyphFormat, GlyphImage, PixelOffset, PixelSize};

mod block;
mod braille;
mod mask;

use mask::Mask;

type Draw = fn(&mut Mask, u32);

fn drawer(ch: char) -> Option<Draw> {
    match ch as u32 {
        0x2580..=0x259F => Some(block::draw),
        0x2800..=0x28FF => Some(braille::draw),
        _ => None,
    }
}

/// Whether a character has a built-in sprite.
pub fn sprite_supported(ch: char) -> bool {
    drawer(ch).is_some()
}

/// Rasterize a built-in glyph over `width` cells. The mask starts at the cell origin.
///
/// Returns `None` if the character has no sprite or its image dimensions are invalid.
pub fn rasterize_sprite(ch: char, width: u8, metrics: &CellMetrics) -> Option<GlyphImage> {
    let draw = drawer(ch)?;
    let size = PixelSize {
        width: metrics.cell.width.checked_mul(u32::from(width))?,
        height: metrics.cell.height,
    };
    let mut mask = Mask::new(size)?;
    draw(&mut mask, ch as u32);
    Some(GlyphImage {
        format: GlyphFormat::Mask,
        size,
        offset: PixelOffset::default(),
        pixels: mask.pixels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metrics(width: u32, height: u32, thickness: u32) -> CellMetrics {
        CellMetrics {
            cell: PixelSize { width, height },
            baseline: height,
            underline_position: 0,
            underline_thickness: 1,
            strikethrough_position: 0,
            strikethrough_thickness: 1,
            box_thickness: thickness,
        }
    }

    #[test]
    fn complementary_blocks_share_one_cut() {
        for width in 1..=16 {
            for height in 1..=16 {
                let metrics = metrics(width, height, 1);
                for (first, second) in [('▀', '▄'), ('▌', '▐'), ('▚', '▞')] {
                    let first = rasterize_sprite(first, 1, &metrics).unwrap();
                    let second = rasterize_sprite(second, 1, &metrics).unwrap();
                    assert!(
                        first
                            .pixels
                            .iter()
                            .zip(second.pixels)
                            .all(|(&a, b)| a ^ b == 255)
                    );
                }
            }
        }
    }
}
