//! Rasterized glyphs, independent of where they came from.

use crate::geometry::{PixelOffset, PixelSize};

/// How a [`GlyphImage`] stores its pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GlyphFormat {
    /// One coverage byte per pixel, tinted with the cell's foreground.
    Mask,
    /// Four bytes per pixel, straight-alpha sRGB RGBA, drawn as is.
    Color,
}

/// A rasterized glyph. Rows are tightly packed, top to bottom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlyphImage {
    pub format: GlyphFormat,
    pub size: PixelSize,
    /// From the top-left corner of the glyph's first cell to the top-left corner of the image.
    pub offset: PixelOffset,
    pub pixels: Vec<u8>,
}
