//! Fonts, shaping, glyph rasterization and atlas packing for a cell grid.
//!
//! Knows nothing about windows, GPUs or tui-lipan: it turns a grapheme, a style and a cell box
//! into pixels.

mod accents;
mod atlas;
mod config;
mod coverage;
mod discovery;
mod face;
mod fit;
mod fonts;
mod geometry;
mod glyph;
mod library;
mod metrics;
mod outline;
mod raster;
mod sprite;
mod unicode;

pub use atlas::{Atlas, AtlasError, AtlasLimits, AtlasSlot};
pub use config::{FontConfig, FontError, FontFeature, FontVariation, Hinting, IconSpan, Ligatures};
pub use discovery::{SystemFontSnapshot, SystemFonts};
pub use fonts::{Fonts, LineGlyph, LineSpan, ShapedLine};
pub use geometry::{CellMetrics, LogicalPx, PixelOffset, PixelRect, PixelSize, ScaleFactor};
pub use glyph::{FaceStyle, GlyphFormat, GlyphImage, GlyphKey, PlacedGlyph, ShapeCell};
pub use sprite::{rasterize_sprite, sprite_supported};
