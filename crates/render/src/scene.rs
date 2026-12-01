//! The retained, host-neutral description of one frame.
//!
//! A scene holds everything that is on screen, not a delta. [`Damage`] only says which rows differ
//! from the scene last given to the renderer.

use std::ops::Range;

use tui_lipan_desktop_text::{CellMetrics, PixelRect, PixelSize, PlacedGlyph};

/// A straight-alpha sRGB color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rgba(pub [u8; 4]);

/// A position in physical pixels, y down. Fractional only while something moves.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PixelPoint {
    pub x: f32,
    pub y: f32,
}

/// One frame. Surfaces are ordered back to front.
#[derive(Debug, Clone, PartialEq)]
pub struct Scene {
    pub size: PixelSize,
    pub metrics: CellMetrics,
    /// Fills the window under every surface. Windows are opaque, so its alpha is ignored.
    pub background: Rgba,
    pub surfaces: Vec<Surface>,
    pub cursor: Option<Cursor>,
}

/// Identifies a surface from one scene to the next. Unique within a scene.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SurfaceId(pub u64);

/// A grid of cells.
#[derive(Debug, Clone, PartialEq)]
pub struct Surface {
    pub id: SurfaceId,
    /// Window position of the top-left cell. Drawn at the nearest whole pixel, so text stays sharp
    /// and cells never separate while the surface moves.
    pub origin: PixelPoint,
    /// In window pixels.
    pub clip: PixelRect,
    /// Applied to the finished surface, so overlapping content does not blend twice.
    pub opacity: f32,
    pub columns: u16,
    pub rows: Vec<Row>,
    /// What changed inside the rows. A changed origin, clip, opacity or stacking order, and a new or
    /// removed surface, are noticed without it.
    pub damage: Damage,
}

/// One row of a [`Surface`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Row {
    /// Sorted by column, not overlapping. Cells without a run show what is below the surface.
    pub backgrounds: Vec<BackgroundRun>,
    pub glyphs: Vec<Glyph>,
    pub decorations: Vec<Decoration>,
}

impl Row {
    /// The background of a cell, when the row paints one.
    pub(crate) fn background(&self, column: u16) -> Option<Rgba> {
        let after = (self.backgrounds).partition_point(|run| run.columns.start <= column);
        let run = self.backgrounds.get(after.checked_sub(1)?)?;
        run.columns.contains(&column).then_some(run.color)
    }
}

/// Cells sharing a background color.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackgroundRun {
    pub columns: Range<u16>,
    pub color: Rgba,
}

/// A placed glyph. The color tints masks; color glyphs ignore it.
#[derive(Debug, Clone, PartialEq)]
pub struct Glyph {
    pub placed: PlacedGlyph,
    pub color: Rgba,
}

/// A line across a range of cells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decoration {
    pub kind: DecorationKind,
    pub columns: Range<u16>,
    pub color: Rgba,
}

/// Underlines are drawn under the text, the strikethrough over it. Patterns continue from one
/// decoration into the next, whatever their colors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DecorationKind {
    Underline,
    DoubleUnderline,
    CurlyUnderline,
    DottedUnderline,
    DashedUnderline,
    Strikethrough,
}

/// What changed in a surface since the scene last given to the renderer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Damage {
    None,
    Rows(Vec<u16>),
    Full,
}

/// The text cursor, drawn over its surface and under the surfaces above it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor {
    pub surface: SurfaceId,
    pub row: u16,
    pub columns: Range<u16>,
    pub shape: CursorShape,
    pub color: Rgba,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CursorShape {
    /// Text inside the block takes `text`.
    Block {
        text: Rgba,
    },
    Hollow,
    Bar,
    Underline,
}
