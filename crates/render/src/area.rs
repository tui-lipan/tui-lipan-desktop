//! Integer pixel rectangles as edges, for clipping and damage.

use tui_lipan_desktop_text::{PixelOffset, PixelRect, PixelSize};

/// Half-open. Empty when an edge pair is equal or inverted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Area {
    pub(crate) left: i32,
    pub(crate) top: i32,
    pub(crate) right: i32,
    pub(crate) bottom: i32,
}

impl Area {
    pub(crate) fn at(left: i32, top: i32, width: u32, height: u32) -> Self {
        Self {
            left,
            top,
            right: left.saturating_add_unsigned(width),
            bottom: top.saturating_add_unsigned(height),
        }
    }

    pub(crate) fn of_size(size: PixelSize) -> Self {
        Self::at(0, 0, size.width, size.height)
    }

    pub(crate) fn is_empty(self) -> bool {
        self.left >= self.right || self.top >= self.bottom
    }

    pub(crate) fn intersect(self, other: Self) -> Self {
        Self {
            left: self.left.max(other.left),
            top: self.top.max(other.top),
            right: self.right.min(other.right),
            bottom: self.bottom.min(other.bottom),
        }
    }

    pub(crate) fn intersects(self, other: Self) -> bool {
        !self.intersect(other).is_empty()
    }

    /// The smallest area holding both. Empty areas hold nothing.
    pub(crate) fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        Self {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }

    /// What of this area lies outside `other`: up to four areas that do not overlap.
    pub(crate) fn minus(self, other: Self) -> impl Iterator<Item = Self> {
        let cut = self.intersect(other);
        let pieces = if cut.is_empty() {
            [self, Self::default(), Self::default(), Self::default()]
        } else {
            [
                Self {
                    bottom: cut.top,
                    ..self
                },
                Self {
                    top: cut.bottom,
                    ..self
                },
                Self {
                    left: self.left,
                    right: cut.left,
                    ..cut
                },
                Self {
                    left: cut.right,
                    right: self.right,
                    ..cut
                },
            ]
        };
        pieces.into_iter().filter(|piece| !piece.is_empty())
    }

    pub(crate) fn contains(self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }

    pub(crate) fn translate(self, offset: PixelOffset) -> Self {
        if self.is_empty() {
            return Self::default();
        }
        Self {
            left: self.left.saturating_add(offset.x),
            top: self.top.saturating_add(offset.y),
            right: self.right.saturating_add(offset.x),
            bottom: self.bottom.saturating_add(offset.y),
        }
    }
}

impl From<PixelRect> for Area {
    fn from(rect: PixelRect) -> Self {
        Self::at(
            rect.origin.x,
            rect.origin.y,
            rect.size.width,
            rect.size.height,
        )
    }
}
