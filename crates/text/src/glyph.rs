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

/// A cell to shape: one grapheme and the cells it covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShapeCell<'a> {
    pub column: u16,
    pub width: u8,
    pub grapheme: &'a str,
    pub style: FaceStyle,
}

/// Which face of a family draws a cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FaceStyle {
    #[default]
    Regular,
    Bold,
    Italic,
    BoldItalic,
}

/// Names a glyph of one [`Fonts`] at the scale it was shaped for.
///
/// [`Fonts`]: crate::Fonts
///
/// Keys do not outlive their fonts or a scale change: shape again after [`Fonts::set_scale`], and drop what was
/// cached by key.
///
/// [`Fonts::set_scale`]: crate::Fonts::set_scale
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GlyphKey {
    /// The fonts and scale the key belongs to, unique in the process, so stale keys never hit.
    pub(crate) epoch: u64,
    pub(crate) source: GlyphSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum GlyphSource {
    Font {
        face: FaceId,
        glyph: u32,
        fit: Fit,
    },
    /// On a baseline in pixels, independent of the cell font size.
    Line {
        face: FaceId,
        glyph: u16,
        size: u32,
        stretch: u32,
    },
    /// Drawn by us, over `width` cells.
    Sprite {
        symbol: char,
        width: u8,
    },
}

/// An index into the loaded faces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct FaceId(pub(crate) u16);

/// How a font glyph is fitted into the cells it covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Fit {
    /// Drawn where the font puts it.
    Natural,
    /// Drawn where the font puts it, at this many 255ths of its size. For clusters of several
    /// glyphs, which shrink together.
    Shrunk { scale: u8 },
    /// Centered in one cell, or at the start of `width` cells, and shrunk when it does not fit.
    Cells { width: u8 },
    /// A symbol, placed by its Nerd Font rule if it has one, and never larger than `width` cells.
    Icon { symbol: char, width: u8 },
    /// As large as fits in `width` cells.
    Emoji { width: u8 },
}

/// A glyph and where it goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlacedGlyph {
    pub key: GlyphKey,
    /// The first cell the glyph belongs to.
    pub column: u16,
    /// Added to the top-left corner of that cell, before [`GlyphImage::offset`].
    pub offset: PixelOffset,
}
