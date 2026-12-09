//! Text drag images: a label drawn with the window's fonts, for a drag out of the window.

use tui_lipan_desktop_text::{FaceStyle, Fonts, GlyphFormat, PlacedGlyph, ShapeCell};
use unicode_width::UnicodeWidthChar;

use crate::palette::Palette;

/// The most a label shows: longer text is cut.
const MAX_LINES: usize = 8;
const MAX_COLUMNS: usize = 80;

/// A drawn label: width, height and straight-alpha RGBA rows.
pub(crate) struct Label {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) pixels: Vec<u8>,
}

/// Draw `text` in the palette's foreground, on its background when `opaque`.
pub(crate) fn render(
    fonts: &mut Fonts,
    text: &str,
    palette: &Palette,
    opaque: bool,
) -> Option<Label> {
    let lines: Vec<Vec<String>> = text
        .lines()
        .take(MAX_LINES)
        .map(cells)
        .filter(|cells| !cells.is_empty())
        .collect();
    let columns = lines.iter().map(Vec::len).max()?;
    let cell = fonts.metrics().cell;
    let pad = [cell.width / 2, cell.height / 4];
    let width = u32::try_from(columns).ok()? * cell.width + pad[0] * 2;
    let height = u32::try_from(lines.len()).ok()? * cell.height + pad[1] * 2;
    let mut canvas = Canvas::new(width, height);
    if opaque {
        let [r, g, b] = palette.background;
        canvas.fill([r, g, b, 255]);
    }
    let [r, g, b] = palette.foreground;
    let mut placed = Vec::new();
    for (row, line) in lines.iter().enumerate() {
        // A wide grapheme fills its cell and the next, which holds an empty string.
        let shape: Vec<ShapeCell<'_>> = line
            .iter()
            .enumerate()
            .filter(|(_, grapheme)| !grapheme.is_empty())
            .filter_map(|(column, grapheme)| {
                Some(ShapeCell {
                    column: u16::try_from(column).ok()?,
                    width: u8::from(line.get(column + 1).is_some_and(String::is_empty)) + 1,
                    grapheme,
                    style: FaceStyle::Regular,
                })
            })
            .collect();
        placed.clear();
        fonts.shape(&shape, &mut placed);
        let top = pad[1] + u32::try_from(row).ok()? * cell.height;
        for glyph in &placed {
            draw(
                fonts,
                glyph,
                [pad[0], top],
                cell.width,
                [r, g, b],
                &mut canvas,
            );
        }
    }
    Some(Label {
        width,
        height,
        pixels: canvas.pixels,
    })
}

/// The graphemes of `line`, one per cell, with an empty cell after each wide one.
fn cells(line: &str) -> Vec<String> {
    let mut cells: Vec<String> = Vec::new();
    for character in line.chars() {
        let width = if character == '\t' {
            1
        } else {
            character.width().unwrap_or(0)
        };
        if width == 0 {
            // Combining marks join the grapheme before them.
            if let Some(last) = cells.iter_mut().rev().find(|cell| !cell.is_empty()) {
                last.push(character);
            }
            continue;
        }
        if cells.len() + width > MAX_COLUMNS {
            break;
        }
        cells.push(if character == '\t' {
            " ".into()
        } else {
            character.to_string()
        });
        if width == 2 {
            cells.push(String::new());
        }
    }
    cells
}

fn draw(
    fonts: &mut Fonts,
    glyph: &PlacedGlyph,
    origin: [u32; 2],
    cell_width: u32,
    color: [u8; 3],
    canvas: &mut Canvas,
) {
    let Some(image) = fonts.rasterize(glyph.key) else {
        return;
    };
    let left = i64::from(origin[0])
        + i64::from(glyph.column) * i64::from(cell_width)
        + i64::from(glyph.offset.x)
        + i64::from(image.offset.x);
    let top = i64::from(origin[1]) + i64::from(glyph.offset.y) + i64::from(image.offset.y);
    for y in 0..image.size.height {
        for x in 0..image.size.width {
            let at = (y * image.size.width + x) as usize;
            let source = match image.format {
                GlyphFormat::Mask => [color[0], color[1], color[2], image.pixels[at]],
                GlyphFormat::Color => {
                    let pixel = &image.pixels[at * 4..at * 4 + 4];
                    [pixel[0], pixel[1], pixel[2], pixel[3]]
                }
            };
            canvas.blend(left + i64::from(x), top + i64::from(y), source);
        }
    }
}

struct Canvas {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

impl Canvas {
    fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            pixels: vec![0; width as usize * height as usize * 4],
        }
    }

    fn fill(&mut self, color: [u8; 4]) {
        for pixel in self.pixels.chunks_exact_mut(4) {
            pixel.copy_from_slice(&color);
        }
    }

    /// Draw a straight-alpha pixel over what is there.
    fn blend(&mut self, x: i64, y: i64, source: [u8; 4]) {
        let (Ok(x), Ok(y)) = (u32::try_from(x), u32::try_from(y)) else {
            return;
        };
        if x >= self.width || y >= self.height || source[3] == 0 {
            return;
        }
        let at = (y as usize * self.width as usize + x as usize) * 4;
        let below = &mut self.pixels[at..at + 4];
        let source_alpha = f32::from(source[3]) / 255.0;
        let below_alpha = f32::from(below[3]) / 255.0;
        let alpha = source_alpha + below_alpha * (1.0 - source_alpha);
        for channel in 0..3 {
            let mixed = (f32::from(source[channel]) * source_alpha
                + f32::from(below[channel]) * below_alpha * (1.0 - source_alpha))
                / alpha;
            below[channel] = to_byte(mixed);
        }
        below[3] = to_byte(alpha * 255.0);
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn to_byte(value: f32) -> u8 {
    value.round().clamp(0.0, 255.0) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_characters_take_two_cells_and_marks_join_their_letter() {
        assert_eq!(cells("a\u{301}界b"), ["a\u{301}", "界", "", "b"]);
    }
}
