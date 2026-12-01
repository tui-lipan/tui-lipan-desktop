use crate::PixelSize;

/// A tightly packed cell mask, with `pad` pixels around the cell for strokes that reach past it.
/// Coordinates count from the corner of the cell; straight geometry uses half-open pixel bounds.
pub(super) struct Mask {
    /// The cell.
    pub(super) size: PixelSize,
    pub(super) pad: u32,
    pub(super) pixels: Vec<u8>,
    pub(super) thickness: u32,
}

impl Mask {
    pub(super) fn new(size: PixelSize, pad: u32, thickness: u32) -> Option<Self> {
        if size.width == 0 || size.height == 0 {
            return None;
        }
        let [width, height] = [size.width, size.height]
            .map(|length| length.checked_add(pad.checked_mul(2)?).map(|n| n as usize));
        let count = width?.checked_mul(height?)?;
        let mut pixels = Vec::new();
        pixels.try_reserve_exact(count).ok()?;
        pixels.resize(count, 0);
        Some(Self {
            size,
            pad,
            pixels,
            thickness: thickness.max(1),
        })
    }

    pub(super) fn rect(&mut self, x: [u32; 2], y: [u32; 2], coverage: u8) {
        let [left, right] = x.map(|p| p.min(self.size.width) as usize);
        let [top, bottom] = y.map(|p| p.min(self.size.height) as usize);
        let pad = self.pad as usize;
        let stride = self.size.width as usize + 2 * pad;
        if left >= right {
            return;
        }
        for row in top..bottom {
            let start = (row + pad) * stride + pad;
            self.pixels[start + left..start + right].fill(coverage);
        }
    }
    pub(super) fn dimensions(&self) -> [f64; 2] {
        [f64::from(self.size.width), f64::from(self.size.height)]
    }

    pub(super) fn center(&self) -> [f64; 2] {
        [self.size.width, self.size.height].map(|size| {
            let [start, end] = centered(size, self.thickness).map(f64::from);
            start.midpoint(end)
        })
    }

    /// Sample a shape at subpixel centers. Composite separate shapes by maximum coverage.
    pub(super) fn sample(&mut self, contains: impl Fn(f64, f64) -> bool) {
        self.sample_shade(255, contains);
    }

    pub(super) fn sample_shade(&mut self, shade: u8, contains: impl Fn(f64, f64) -> bool) {
        const SIDE: u32 = 8;
        const COUNT: u32 = SIDE * SIDE;
        let pad = f64::from(self.pad);
        let width = self.size.width + 2 * self.pad;
        for row in 0..self.size.height + 2 * self.pad {
            for col in 0..width {
                let index = row as usize * width as usize + col as usize;
                if self.pixels[index] == 255 {
                    continue;
                }
                let mut covered = 0;
                for sy in 0..SIDE {
                    let y = f64::from(row) - pad + (f64::from(sy) + 0.5) / f64::from(SIDE);
                    for sx in 0..SIDE {
                        let x = f64::from(col) - pad + (f64::from(sx) + 0.5) / f64::from(SIDE);
                        covered += u32::from(contains(x, y));
                    }
                }
                let alpha = (covered * u32::from(shade) + COUNT / 2) / COUNT;
                self.pixels[index] = self.pixels[index].max(u8::try_from(alpha).unwrap_or(255));
            }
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
