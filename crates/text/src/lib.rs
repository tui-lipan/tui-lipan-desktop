//! Fonts, shaping, glyph rasterization and atlas packing for a cell grid.
//!
//! Knows nothing about windows, GPUs or tui-lipan: it turns a grapheme, a style and a cell box
//! into pixels.

mod geometry;
mod glyph;
mod sprite;

pub use geometry::{CellMetrics, LogicalPx, PixelOffset, PixelRect, PixelSize, ScaleFactor};
pub use glyph::{GlyphFormat, GlyphImage};
pub use sprite::{rasterize_sprite, sprite_supported};
