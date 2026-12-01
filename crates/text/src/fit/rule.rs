//! Placing a glyph's ink inside its cells.
//!
//! The rules and their arithmetic follow Ghostty's `font/Glyph.zig` (MIT, see LICENSE-ghostty), so
//! icons have the size and position they have there. Coordinates are relative to the bottom-left
//! corner of the first cell, y up.

/// An ink box in pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Ink {
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) width: f64,
    pub(crate) height: f64,
}

/// The unrounded dimensions of the primary face within its whole-pixel cell.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Frame {
    pub(crate) cell_width: f64,
    pub(crate) cell_height: f64,
    pub(crate) face_width: f64,
    pub(crate) face_height: f64,
    /// From the bottom of the cell to the bottom of the face.
    pub(crate) face_y: f64,
    /// The height icons are fitted to in one cell.
    pub(crate) icon_height: f64,
}

/// How a glyph is sized and aligned.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Rule {
    pub(crate) size: Size,
    pub(crate) height: Height,
    pub(crate) align_horizontal: Align,
    pub(crate) align_vertical: Align,
    pub(crate) pad_top: f64,
    pub(crate) pad_left: f64,
    pub(crate) pad_right: f64,
    pub(crate) pad_bottom: f64,
    /// The glyph's box relative to the group of glyphs scaled together with it.
    pub(crate) relative_width: f64,
    pub(crate) relative_height: f64,
    pub(crate) relative_x: f64,
    pub(crate) relative_y: f64,
    /// The widest shape to stretch to, width over height.
    pub(crate) max_xy_ratio: Option<f64>,
    /// The most cells to use.
    pub(crate) max_width: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Size {
    None,
    /// Shrink to fit.
    Fit,
    /// Shrink or grow to fit.
    Cover,
    /// Shrink to fit, and grow to fill at least one cell.
    FitCover1,
    /// Fill both directions.
    Stretch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Align {
    None,
    /// Left or bottom.
    Start,
    /// Right or top.
    End,
    Center,
    /// Centered on the first cell, however many are used.
    Center1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Height {
    Cell,
    Icon,
}

impl Rule {
    pub(crate) const NONE: Self = Self {
        size: Size::None,
        height: Height::Cell,
        align_horizontal: Align::None,
        align_vertical: Align::None,
        pad_top: 0.0,
        pad_left: 0.0,
        pad_right: 0.0,
        pad_bottom: 0.0,
        relative_width: 1.0,
        relative_height: 1.0,
        relative_x: 0.0,
        relative_y: 0.0,
        max_xy_ratio: None,
        max_width: 2,
    };

    /// Symbols without a Nerd Font rule: shrunk when too large, otherwise left alone.
    pub(crate) const SYMBOL: Self = Self {
        size: Size::Fit,
        ..Self::NONE
    };

    /// Emoji: as large as fits, centered, a little apart from its neighbors.
    pub(crate) const EMOJI: Self = Self {
        size: Size::Cover,
        align_horizontal: Align::Center,
        align_vertical: Align::Center,
        pad_left: 0.025,
        pad_right: 0.025,
        ..Self::NONE
    };

    /// Where `ink` goes when it may use `width` cells.
    pub(crate) fn place(&self, ink: Ink, frame: Frame, width: u8) -> Ink {
        if self.size != Size::Stretch {
            return self.place_in(ink, frame, width);
        }
        // Stretched glyphs join across cells, so they follow the grid instead of the face.
        let grid = Frame {
            face_width: frame.cell_width,
            face_height: frame.cell_height,
            face_y: 0.0,
            ..frame
        };
        let unpadded = Self {
            pad_top: self.pad_top.max(0.0),
            pad_left: self.pad_left.max(0.0),
            pad_right: self.pad_right.max(0.0),
            pad_bottom: self.pad_bottom.max(0.0),
            ..*self
        };
        unpadded.place_in(ink, grid, width)
    }

    fn place_in(&self, ink: Ink, frame: Frame, width: u8) -> Ink {
        // Extra wide faces never stretch over two cells.
        let width = if self.size == Size::Stretch && frame.face_width > 0.9 * frame.face_height {
            1
        } else {
            self.max_width.min(width)
        };
        let mut group = Ink {
            width: ink.width / self.relative_width,
            height: ink.height / self.relative_height,
            ..ink
        };
        group.x -= group.width * self.relative_x;
        group.y -= group.height * self.relative_y;

        let (scale_x, scale_y) = self.scale(group, frame, width);
        group.x += group.width * (1.0 - scale_x) / 2.0;
        group.y += group.height * (1.0 - scale_y) / 2.0;
        group.width *= scale_x;
        group.height *= scale_y;
        group.y = self.aligned_y(group, frame);
        group.x = self.aligned_x(group, frame, width);
        Ink {
            x: group.x + group.width * self.relative_x,
            y: group.y + group.height * self.relative_y,
            width: ink.width * scale_x,
            height: ink.height * scale_y,
        }
    }

    fn scale(&self, group: Ink, frame: Frame, width: u8) -> (f64, f64) {
        if self.size == Size::None {
            return (1.0, 1.0);
        }
        let height = match self.height {
            Height::Icon if width <= 1 => frame.icon_height,
            Height::Icon | Height::Cell => frame.face_height,
        };
        let target_width = (f64::from(width) - self.pad_left - self.pad_right) * frame.face_width;
        let target_height = (1.0 - self.pad_bottom - self.pad_top) * height;
        let scale_x = target_width / group.width;
        let scale_y = target_height / group.height;
        let uniform = scale_x.min(scale_y);
        let (mut scale_x, scale_y) = match self.size {
            Size::None => (1.0, 1.0),
            Size::Fit => (uniform.min(1.0), uniform.min(1.0)),
            Size::Cover => (uniform, uniform),
            Size::FitCover1 => {
                let scale = if width > 1 && uniform > 1.0 {
                    self.scale(group, frame, 1).1.max(1.0)
                } else {
                    uniform
                };
                (scale, scale)
            }
            Size::Stretch => (scale_x, scale_y),
        };
        if let Some(ratio) = self.max_xy_ratio
            && group.width * scale_x > group.height * scale_y * ratio
        {
            scale_x = group.height * scale_y * ratio / group.width;
        }
        (scale_x, scale_y)
    }

    fn aligned_y(&self, group: Ink, frame: Frame) -> f64 {
        if self.size == Size::None && self.align_vertical == Align::None {
            return group.y;
        }
        let start = frame.face_y + self.pad_bottom * frame.face_height;
        let end =
            frame.face_y + frame.face_height - group.height - self.pad_top * frame.face_height;
        let center = f64::midpoint(start, end);
        match self.align_vertical {
            Align::None if end < start => center,
            Align::None => group.y.min(end).max(start),
            Align::Start => start,
            Align::End => end,
            Align::Center | Align::Center1 => center,
        }
    }

    fn aligned_x(&self, group: Ink, frame: Frame, width: u8) -> f64 {
        if self.size == Size::None && self.align_horizontal == Align::None {
            return group.x;
        }
        let span = frame.face_width + f64::from(width.saturating_sub(1)) * frame.cell_width;
        let start = self.pad_left * frame.face_width;
        let end = span - group.width - self.pad_right * frame.face_width;
        match self.align_horizontal {
            // The left side wins when there is not enough room.
            Align::None => group.x.min(end).max(start),
            Align::Start => start,
            Align::End => end.max(start),
            Align::Center => start.max(f64::midpoint(start, end)),
            Align::Center1 => {
                let end1 = frame.face_width - group.width - self.pad_right * frame.face_width;
                f64::midpoint(start, end1).max(start)
            }
        }
    }
}
