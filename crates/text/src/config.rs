//! What the host asks for: families, size and shaping options.

use crate::geometry::LogicalPx;

/// The fonts a grid is drawn with.
#[derive(Debug, Clone, PartialEq)]
pub struct FontConfig {
    /// Family names in order of preference. The first installed one sets the cell size, the others
    /// come before the system's fallbacks. Empty means the system monospace font.
    pub families: Vec<String>,
    /// The em size.
    pub size: LogicalPx,
    pub ligatures: Ligatures,
    /// OpenType features for the configured families, such as `zero` or `ss01`.
    pub features: Vec<FontFeature>,
    /// Axis values for the configured families, when they are variable fonts.
    pub variations: Vec<FontVariation>,
    pub hinting: Hinting,
    pub icons: IconSpan,
    /// Signed offset to the natural row height, in logical pixels.
    pub adjust_cell_height: LogicalPx,
}

impl Default for FontConfig {
    fn default() -> Self {
        Self {
            families: Vec::new(),
            size: LogicalPx(16.0),
            ligatures: Ligatures::default(),
            features: Vec::new(),
            variations: Vec::new(),
            hinting: Hinting::default(),
            icons: IconSpan::default(),
            adjust_cell_height: LogicalPx(0.0),
        }
    }
}

/// Whether glyphs may combine across cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Ligatures {
    #[default]
    Off,
    On,
}

/// How outlines are fitted to the pixel grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Hinting {
    /// Vertical fitting only, as `FreeType`'s light autohinter does.
    #[default]
    Light,
    None,
}

/// How many cells an icon from a Nerd Font may cover.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IconSpan {
    /// Only the cells its grapheme was given.
    OwnCells,
    /// Also the blank cell after it, when it is in the shaped run.
    #[default]
    NextBlank,
}

/// An OpenType feature setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FontFeature {
    pub tag: [u8; 4],
    pub value: u32,
}

/// A variable font axis setting.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FontVariation {
    pub axis: [u8; 4],
    pub value: f32,
}

/// Why fonts could not be set up.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FontError {
    #[error("no usable font found")]
    NoFont,
    #[error("the font size must be a positive number of pixels")]
    InvalidSize,
    #[error("the cell height adjustment must be a finite number of pixels")]
    InvalidCellHeight,
}
