//! Built-in cell glyphs, rasterized from geometry.

use crate::{CellMetrics, GlyphFormat, GlyphImage, PixelOffset, PixelSize};

mod block;
mod box_drawing;
mod braille;
mod branch;
mod geometry;
mod legacy;
mod legacy_data;
mod legacy_supplement;
mod mask;
mod powerline;

use mask::Mask;

type Draw = fn(&mut Mask, u32);

fn drawer(ch: char) -> Option<Draw> {
    match ch as u32 {
        0x2500..=0x257F => Some(box_drawing::draw),
        0x2580..=0x259F => Some(block::draw),
        0x25E2..=0x25E5 | 0x25F8..=0x25FA | 0x25FF => Some(geometry::draw),
        0x2800..=0x28FF => Some(braille::draw),
        0xE0B0..=0xE0BF | 0xE0D2 | 0xE0D4 => Some(powerline::draw),
        0xF5D0..=0xF60D => Some(branch::draw),
        0x1FB00..=0x1FB92 | 0x1FB94..=0x1FBAF | 0x1FBBD..=0x1FBBF | 0x1FBCE..=0x1FBEF => {
            Some(legacy::draw)
        }
        0x1CC1B..=0x1CC1E
        | 0x1CC21..=0x1CC3F
        | 0x1CD00..=0x1CDE5
        | 0x1CE00..=0x1CE01
        | 0x1CE0B..=0x1CE0C
        | 0x1CE16..=0x1CE19
        | 0x1CE51..=0x1CEAF => Some(legacy_supplement::draw),
        _ => None,
    }
}

/// Whether a character has a built-in sprite.
pub fn sprite_supported(ch: char) -> bool {
    drawer(ch).is_some()
}

/// How far a glyph's strokes reach past the corners of its cell, so that the ends of diagonals in
/// neighboring cells overlap instead of leaving a notch.
fn overhang(ch: char, thickness: u32) -> u32 {
    match ch as u32 {
        0x2571..=0x2573 | 0xE0B9 | 0xE0BB | 0xE0BD | 0xE0BF | 0x1FBD0..=0x1FBDF => {
            thickness.max(1).saturating_add(1).div_ceil(2)
        }
        _ => 0,
    }
}

/// Rasterize a built-in glyph over `width` cells.
///
/// The image covers the cells exactly, except that diagonals reach past them on every side.
///
/// Returns `None` if the character has no sprite or its image dimensions are invalid.
pub fn rasterize_sprite(ch: char, width: u8, metrics: &CellMetrics) -> Option<GlyphImage> {
    let draw = drawer(ch)?;
    let size = PixelSize {
        width: metrics.cell.width.checked_mul(u32::from(width))?,
        height: metrics.cell.height,
    };
    let pad = overhang(ch, metrics.box_thickness);
    let mut mask = Mask::new(size, pad, metrics.box_thickness)?;
    draw(&mut mask, ch as u32);
    let outset = i32::try_from(pad).ok()?;
    Some(GlyphImage {
        format: GlyphFormat::Mask,
        size: PixelSize {
            width: size.width + 2 * pad,
            height: size.height + 2 * pad,
        },
        offset: PixelOffset {
            x: -outset,
            y: -outset,
        },
        pixels: mask.pixels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    mod contact_sheet;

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
    #[test]
    fn rasterization_uses_the_callers_cell_span() {
        let metrics = metrics(5, 3, 1);
        let image = rasterize_sprite('─', 2, &metrics).unwrap();
        assert_eq!(
            image.size,
            PixelSize {
                width: 10,
                height: 3
            }
        );
        assert_eq!(image.offset, PixelOffset::default());
        assert_eq!(image.format, GlyphFormat::Mask);
        assert_eq!(
            image.pixels,
            [0; 10]
                .into_iter()
                .chain([255; 10])
                .chain([0; 10])
                .collect::<Vec<_>>()
        );
        assert!(rasterize_sprite('─', 0, &metrics).is_none());
        assert!(rasterize_sprite('A', 1, &metrics).is_none());
    }

    #[test]
    fn connecting_strokes_match_at_cell_edges() {
        for (width, height, thickness) in [
            (3, 5, 1),
            (4, 6, 1),
            (7, 13, 1),
            (9, 17, 1),
            (12, 20, 2),
            (15, 29, 2),
            (21, 39, 3),
        ] {
            let metrics = metrics(width, height, thickness);
            for (horizontal, pairs) in [
                (
                    true,
                    [
                        ('╭', '─'),
                        ('╔', '═'),
                        ('╒', '═'),
                        ('┏', '━'),
                        ('╾', '─'),
                        ('', ''),
                    ],
                ),
                (
                    false,
                    [
                        ('╭', '│'),
                        ('╔', '║'),
                        ('╓', '║'),
                        ('┏', '┃'),
                        ('╿', '│'),
                        ('', ''),
                    ],
                ),
            ] {
                for (first, second) in pairs {
                    // At three pixels a double rail occupies the corner shared by both edges.
                    if width == 3 && matches!(first, '╔' | '╓' | '╒') {
                        continue;
                    }
                    let a = rasterize_sprite(first, 1, &metrics).unwrap();
                    let b = rasterize_sprite(second, 1, &metrics).unwrap();
                    if horizontal {
                        let width = width as usize;
                        for (a, b) in a
                            .pixels
                            .chunks_exact(width)
                            .zip(b.pixels.chunks_exact(width))
                        {
                            assert_eq!(a[width - 1], b[0], "{first}{second} at {width}×{height}");
                        }
                    } else {
                        let width = width as usize;
                        assert_eq!(
                            &a.pixels[a.pixels.len() - width..],
                            &b.pixels[..width],
                            "{first}{second} at {width}×{height}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn diagonals_continue_through_the_corner() {
        for (width, height, thickness) in [(7, 16, 1), (10, 21, 1), (14, 32, 2), (19, 42, 2)] {
            let image = rasterize_sprite('╲', 1, &metrics(width, height, thickness)).unwrap();
            // The line in one cell and in the next one, down and to the right.
            let mut rows = vec![0_u32; 2 * height as usize];
            for cell in 0..2 {
                let top = i64::from(cell * height) + i64::from(image.offset.y);
                for (y, row) in image.pixels.chunks(image.size.width as usize).enumerate() {
                    let y = usize::try_from(top + i64::try_from(y).unwrap());
                    if let Some(total) = y.ok().and_then(|y| rows.get_mut(y)) {
                        *total += row.iter().map(|&pixel| u32::from(pixel)).sum::<u32>();
                    }
                }
            }
            // No row around the corner has less ink than the line elsewhere.
            let middle = rows[height as usize / 4..height as usize / 2]
                .iter()
                .min()
                .unwrap();
            for row in height as usize - 2..height as usize + 2 {
                assert!(
                    rows[row] * 10 >= middle * 9,
                    "row {row} at {width}×{height}: {rows:?}"
                );
            }
        }
    }

    #[test]
    fn a_branch_of_a_double_line_leaves_its_gap_open() {
        let metrics = metrics(7, 16, 1);
        for (ch, gap, branch) in [
            ('╟', [3, 7], [4, 7]),
            ('╢', [3, 7], [2, 7]),
            ('╤', [3, 7], [3, 8]),
            ('╧', [3, 7], [3, 6]),
        ] {
            let image = rasterize_sprite(ch, 1, &metrics).unwrap();
            let at = |[x, y]: [usize; 2]| image.pixels[y * 7 + x];
            assert_eq!([at(gap), at(branch)], [0, 255], "{ch}");
        }
    }

    #[test]
    fn braille_dots_are_evenly_spaced() {
        for (cell, side, columns, rows) in [
            ((9, 20), 2, [1, 6], [1, 6, 11, 16]),
            ((12, 26), 3, [1, 8], [1, 8, 15, 22]),
            ((19, 42), 4, [3, 12], [3, 13, 23, 33]),
        ] {
            let image = rasterize_sprite('⣿', 1, &metrics(cell.0, cell.1, 1)).unwrap();
            for (index, &pixel) in image.pixels.iter().enumerate() {
                let (x, y) = (index % cell.0 as usize, index / cell.0 as usize);
                let within = |start: &usize, at| (*start..*start + side).contains(&at);
                let dot = columns.iter().any(|column| within(column, x))
                    && rows.iter().any(|row| within(row, y));
                assert_eq!(pixel == 255, dot, "{x},{y} in {cell:?}");
            }
        }
    }

    #[test]
    fn repeated_dashes_keep_their_phase() {
        for length in 1..=31 {
            let metrics = metrics(length, length, 1);
            for (ch, count, horizontal) in [('┄', 3, true), ('┋', 4, false), ('╌', 2, true)] {
                let image = rasterize_sprite(ch, 1, &metrics).unwrap();
                let length = length as usize;
                let ink = |step: usize| {
                    let index = if horizontal {
                        (length - 1) / 2 * length + step
                    } else {
                        step * length + (length - 1) / 2
                    };
                    image.pixels[index] == 255
                };
                if length < 2 * count {
                    assert!((0..length).all(ink));
                    continue;
                }
                let mut gaps = Vec::new();
                let mut gap = 0;
                let first = (0..length).find(|&step| ink(step)).unwrap();
                for step in (first + 1)..=(first + length) {
                    if ink(step % length) && gap > 0 {
                        gaps.push(gap);
                        gap = 0;
                    } else if !ink(step % length) {
                        gap += 1;
                    }
                }
                assert_eq!(gaps.len(), count, "{ch} at {length}");
                assert!(gaps.iter().all(|&gap| gap == gaps[0]), "{ch} at {length}");
            }
        }
    }
}
