use crate::PixelSize;

/// A tightly packed cell mask. Straight geometry uses half-open physical pixel bounds.
pub(super) struct Mask {
    pub(super) size: PixelSize,
    pub(super) pixels: Vec<u8>,
}

impl Mask {
    pub(super) fn new(size: PixelSize) -> Option<Self> {
        if size.width == 0 || size.height == 0 {
            return None;
        }
        let count = (size.width as usize).checked_mul(size.height as usize)?;
        let mut pixels = Vec::new();
        pixels.try_reserve_exact(count).ok()?;
        pixels.resize(count, 0);
        Some(Self { size, pixels })
    }

    pub(super) fn rect(&mut self, x: [u32; 2], y: [u32; 2], coverage: u8) {
        let [left, right] = x.map(|p| p.min(self.size.width) as usize);
        let [top, bottom] = y.map(|p| p.min(self.size.height) as usize);
        let stride = self.size.width as usize;
        for row in top..bottom {
            self.pixels[row * stride + left..row * stride + right].fill(coverage);
        }
    }
}

/// Integer boundary of a fraction of an axis. Use the same boundary for both sides of a cut.
pub(super) fn split(length: u32, numerator: u32, denominator: u32) -> u32 {
    let rounded = (u64::from(length) * u64::from(numerator) + u64::from(denominator / 2))
        / u64::from(denominator);
    u32::try_from(rounded).unwrap_or(length)
}

pub(super) fn centered(length: u32, thickness: u32) -> [u32; 2] {
    let thickness = thickness.clamp(1, length);
    let start = (length - thickness) / 2;
    [start, start + thickness]
}
