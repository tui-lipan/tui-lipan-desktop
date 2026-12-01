use super::mask::Mask;

pub(super) fn draw(mask: &mut Mask, cp: u32) {
    // Unicode numbers the first three dots down each column, then the two bottom dots.
    const DOTS: [[u32; 2]; 8] = [
        [0, 0],
        [0, 1],
        [0, 2],
        [1, 0],
        [1, 1],
        [1, 2],
        [0, 3],
        [1, 3],
    ];
    let layout = Layout::new(mask.size.width, mask.size.height);
    for (bit, [column, row]) in DOTS.into_iter().enumerate() {
        if cp & (1 << bit) != 0 {
            let x = layout.across.dot(column, layout.side);
            let y = layout.down.dot(row, layout.side);
            mask.rect(x, y, 255);
        }
    }
}

/// Square dots, evenly spaced, so that the gap between cells is as close as can be to the gap within.
struct Layout {
    side: u32,
    across: Axis,
    down: Axis,
}

/// Dots along one axis: margin, dots and gaps between them, margin.
struct Axis {
    length: u32,
    count: u32,
    margin: u32,
    gap: u32,
}

impl Layout {
    fn new(width: u32, height: u32) -> Self {
        let mut side = (width / 4).min(height / 8);
        let mut across = Axis::new(width, 2);
        let mut down = Axis::new(height, 4);
        // Leftover pixels go, in order of need, to dots that would vanish, missing margins, gaps,
        // margins and larger dots.
        let grow_dots = |side: &mut u32, across: &Axis, down: &Axis| {
            if across.left(*side) >= across.count && down.left(*side) >= down.count {
                *side += 1;
            }
        };
        if side == 0 {
            grow_dots(&mut side, &across, &down);
        }
        for axis in [&mut across, &mut down] {
            if axis.margin == 0 && axis.left(side) >= 2 {
                axis.margin = 1;
            }
            if axis.left(side) >= axis.count - 1 {
                axis.gap += 1;
            }
            if axis.left(side) >= 2 {
                axis.margin += 1;
            }
        }
        grow_dots(&mut side, &across, &down);
        Self {
            side: side.max(1),
            across,
            down,
        }
    }
}

impl Axis {
    fn new(length: u32, count: u32) -> Self {
        let gap = length / (2 * count);
        Self {
            length,
            count,
            margin: gap / 2,
            gap,
        }
    }

    /// Pixels not yet given to dots, gaps or margins.
    fn left(&self, side: u32) -> u32 {
        let used = 2 * self.margin + self.count * side + (self.count - 1) * self.gap;
        self.length.saturating_sub(used)
    }

    fn dot(&self, index: u32, side: u32) -> [u32; 2] {
        // In a cell smaller than the dot grid, dots share pixels.
        let start = (self.margin + index * (side + self.gap)).min(self.length.saturating_sub(side));
        [start, start + side]
    }
}
