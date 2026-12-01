//! Physical-pixel geometry. Cell and logical-pixel quantities have their own types.

/// A display scale: physical pixels per logical pixel.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub struct ScaleFactor(pub f64);

/// A length in logical pixels, before the display scale is applied.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub struct LogicalPx(pub f32);

/// A size in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct PixelSize {
    pub width: u32,
    pub height: u32,
}

/// An offset or position in physical pixels, y down.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct PixelOffset {
    pub x: i32,
    pub y: i32,
}

/// A rectangle in physical pixels, y down.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct PixelRect {
    pub origin: PixelOffset,
    pub size: PixelSize,
}

/// The size of one cell and the lines drawn in it, in whole physical pixels.
///
/// Positions are measured from the top edge of the cell to the top edge of the line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CellMetrics {
    pub cell: PixelSize,
    /// From the top edge of the cell to the baseline.
    pub baseline: u32,
    pub underline_position: u32,
    pub underline_thickness: u32,
    pub strikethrough_position: u32,
    pub strikethrough_thickness: u32,
    /// Stroke width of light box-drawing lines.
    pub box_thickness: u32,
}
