//! Which cell colors a translucent window background reaches.
//!
//! A cell background in a translucent color shows what is behind the window. So does a fill glyph
//! (a block, a powerline shape) in that color: apps draw caps, half-row edges and panel borders
//! with them, and they must match the cells beside them. Text always stays opaque.

/// Which cell backgrounds [`DesktopOptions::background_opacity`](crate::DesktopOptions) makes
/// translucent. Fill glyphs (blocks, powerline shapes) in a translucent color are translucent too.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TranslucentCells {
    /// Only cells in the window background color.
    #[default]
    WindowBackground,
    /// Also colors close to the window background: panels, selections, diff tints. Accents stay
    /// opaque, so the text drawn on them stays readable.
    Surfaces,
    /// Every cell background, except reversed cells.
    All,
}

/// How far, in Oklab, a color may be from the window background and still be a surface. Panels
/// and selections of common themes lie within 0.2 of their background, muted and accent colors
/// from 0.3.
const SURFACE_DISTANCE: f32 = 0.25;

/// Decides the alpha of cell colors for one frame.
pub(crate) struct Translucency {
    cells: TranslucentCells,
    window: [u8; 3],
    window_lab: [f32; 3],
    alpha: u8,
    /// The last color decided in [`TranslucentCells::Surfaces`], since runs repeat a color.
    last: Option<([u8; 3], bool)>,
}

impl Translucency {
    pub(crate) fn new(cells: TranslucentCells, window: [u8; 3], alpha: u8) -> Self {
        Self {
            cells,
            window,
            window_lab: oklab(window),
            alpha,
            last: None,
        }
    }

    /// The alpha of `color` painted as background.
    pub(crate) fn alpha(&mut self, color: [u8; 3]) -> u8 {
        if self.alpha == u8::MAX || color == self.window {
            return self.alpha;
        }
        let translucent = match self.cells {
            TranslucentCells::WindowBackground => false,
            TranslucentCells::All => true,
            TranslucentCells::Surfaces => match self.last {
                Some((last, translucent)) if last == color => translucent,
                _ => {
                    let translucent = distance(oklab(color), self.window_lab) <= SURFACE_DISTANCE;
                    self.last = Some((color, translucent));
                    translucent
                }
            },
        };
        if translucent { self.alpha } else { u8::MAX }
    }
}

/// Whether `grapheme` is drawn as a solid area of its color rather than as a stroke: block
/// elements, solid powerline shapes and the block-like legacy computing symbols.
pub(crate) fn is_fill(grapheme: &str) -> bool {
    let mut chars = grapheme.chars();
    let (Some(ch), None) = (chars.next(), chars.next()) else {
        return false;
    };
    matches!(
        u32::from(ch),
        0x2580..=0x259F
            | 0xE0B0 | 0xE0B2 | 0xE0B4 | 0xE0B6
            | 0xE0B8 | 0xE0BA | 0xE0BC | 0xE0BE
            | 0xE0D2 | 0xE0D4
            | 0x1FB00..=0x1FB9F
            | 0x1CD00..=0x1CDE5
    )
}

fn distance(from: [f32; 3], to: [f32; 3]) -> f32 {
    from.iter()
        .zip(to)
        .map(|(one, other)| (one - other).powi(2))
        .sum::<f32>()
        .sqrt()
}

/// An sRGB color in Oklab: lightness, then the green-red and blue-yellow axes.
fn oklab(color: [u8; 3]) -> [f32; 3] {
    let [red, green, blue] = color.map(|channel| {
        let value = f32::from(channel) / 255.0;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    });
    let long = (0.412_221_46 * red + 0.536_332_55 * green + 0.051_445_995 * blue).cbrt();
    let medium = (0.211_903_5 * red + 0.680_699_5 * green + 0.107_396_96 * blue).cbrt();
    let short = (0.088_302_46 * red + 0.281_718_85 * green + 0.629_978_7 * blue).cbrt();
    [
        0.210_454_26 * long + 0.793_617_8 * medium - 0.004_072_047 * short,
        1.977_998_5 * long - 2.428_592_2 * medium + 0.450_593_7 * short,
        0.025_904_037 * long + 0.782_771_77 * medium - 0.808_675_77 * short,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Panels and selections stay surfaces; muted and accent colors, which carry dark text in
    /// highlights and pills, turn opaque.
    #[test]
    fn surfaces_keep_near_colors_translucent_and_accents_opaque() {
        let mut dark = Translucency::new(TranslucentCells::Surfaces, [0x0e, 0x0a, 0x14], 77);
        for (color, alpha) in [
            ([0x0e, 0x0a, 0x14], 77),  // the window background
            ([0x1a, 0x14, 0x24], 77),  // panel
            ([0x2a, 0x1f, 0x3d], 77),  // selection
            ([0x5f, 0x4f, 0x78], 255), // muted
            ([0xa9, 0x7c, 0xf5], 255), // accent
        ] {
            assert_eq!(dark.alpha(color), alpha, "{color:02x?}");
        }
        let mut light = Translucency::new(TranslucentCells::Surfaces, [0xef, 0xf1, 0xf5], 77);
        assert_eq!(light.alpha([0xcc, 0xd0, 0xda]), 77);
        assert_eq!(light.alpha([0x88, 0x39, 0xef]), 255);
    }
}
