use tui_lipan::capture::CellModifiers;
use tui_lipan::host::CellRef;
use tui_lipan::style::{Color, HostTerminalColors};

const ANSI: [Color; 16] = [
    Color::Black,
    Color::Red,
    Color::Green,
    Color::Yellow,
    Color::Blue,
    Color::Magenta,
    Color::Cyan,
    Color::Gray,
    Color::DarkGray,
    Color::LightRed,
    Color::LightGreen,
    Color::LightYellow,
    Color::LightBlue,
    Color::LightMagenta,
    Color::LightCyan,
    Color::White,
];

/// Colors the host uses for a frame's symbolic terminal colors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Palette {
    pub foreground: [u8; 3],
    pub background: [u8; 3],
    pub ansi: [[u8; 3]; 16],
    /// Use the bright palette slots for bold text in normal ANSI colors.
    pub bold_is_bright: bool,
    /// The alpha channel used for faint text.
    pub faint_alpha: u8,
}

impl Default for Palette {
    fn default() -> Self {
        Self::dark()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CellColors {
    pub fg: [u8; 4],
    pub bg: [u8; 4],
    pub underline: [u8; 4],
}

impl Palette {
    /// A default dark palette.
    pub fn dark() -> Self {
        Self {
            foreground: [229, 229, 229],
            background: [0, 0, 0],
            ansi: ANSI.map(|color| color.to_rgb().map_or([0; 3], |(r, g, b)| [r, g, b])),
            bold_is_bright: false,
            faint_alpha: 128,
        }
    }

    /// A default light palette with dark text on a light background.
    pub fn light() -> Self {
        Self {
            foreground: [28, 30, 33],
            background: [248, 249, 250],
            ansi: [
                [28, 30, 33],
                [196, 38, 38],
                [25, 135, 62],
                [161, 108, 0],
                [27, 94, 214],
                [147, 51, 180],
                [14, 124, 140],
                [112, 118, 128],
                [90, 96, 106],
                [220, 53, 53],
                [34, 160, 76],
                [191, 128, 0],
                [47, 118, 240],
                [172, 68, 206],
                [18, 148, 168],
                [248, 249, 250],
            ],
            bold_is_bright: false,
            faint_alpha: 128,
        }
    }

    /// Exports this palette in the format `tui-lipan` uses for host terminal colors.
    pub fn to_host_colors(&self) -> HostTerminalColors {
        let [fg_r, fg_g, fg_b] = self.foreground;
        let [bg_r, bg_g, bg_b] = self.background;
        HostTerminalColors {
            ansi: self.ansi.map(|[r, g, b]| Color::Rgb(r, g, b)),
            ansi_reported: HostTerminalColors::ALL_ANSI_REPORTED,
            fg: Color::Rgb(fg_r, fg_g, fg_b),
            bg: Color::Rgb(bg_r, bg_g, bg_b),
            cursor: None,
        }
    }

    /// Builds an effective rendering palette from `colors`, preserving policy flags such as
    /// `bold_is_bright` and `faint_alpha` (and any non-RGB fallback slot) from `base`.
    pub fn from_host_colors(colors: HostTerminalColors, base: &Self) -> Self {
        let rgb = |color: Color, fallback: [u8; 3]| {
            color.to_rgb().map_or(fallback, |(r, g, b)| [r, g, b])
        };
        Self {
            foreground: rgb(colors.fg, base.foreground),
            background: rgb(colors.bg, base.background),
            ansi: std::array::from_fn(|index| rgb(colors.ansi[index], base.ansi[index])),
            bold_is_bright: base.bold_is_bright,
            faint_alpha: base.faint_alpha,
        }
    }

    pub(crate) fn resolve(&self, color: Color, fallback: [u8; 3], brighten: bool) -> [u8; 3] {
        let index = match color {
            Color::Reset => return fallback,
            Color::Rgb(r, g, b) => return [r, g, b],
            Color::Indexed(index) => Some(usize::from(index)),
            color => ANSI.iter().position(|&slot| slot == color),
        };
        if let Some(index) = index.filter(|&index| index < self.ansi.len()) {
            let slot = if brighten && index < 8 {
                index + 8
            } else {
                index
            };
            return self.ansi[slot];
        }
        color.to_rgb().map_or(fallback, |(r, g, b)| [r, g, b])
    }

    pub(crate) fn resolve_cell(
        &self,
        fg_color: Color,
        bg_color: Color,
        underline_color: Color,
        mods: CellModifiers,
        default_bg: [u8; 3],
    ) -> CellColors {
        let mut fg = self.resolve(fg_color, self.foreground, self.bold_is_bright && mods.bold);
        let mut bg = self.resolve(bg_color, default_bg, false);
        if mods.reverse {
            std::mem::swap(&mut fg, &mut bg);
        }
        let underline = self.resolve(underline_color, fg, false);
        let alpha = if mods.dim { self.faint_alpha } else { 255 };
        CellColors {
            fg: with_alpha(fg, alpha),
            bg: with_alpha(bg, 255),
            underline: with_alpha(underline, alpha),
        }
    }

    pub(crate) fn cell_ref(&self, cell: CellRef<'_>, default_bg: [u8; 3]) -> CellColors {
        self.resolve_cell(
            cell.fg(),
            cell.bg(),
            cell.underline_color(),
            cell.modifiers(),
            default_bg,
        )
    }
}

pub(crate) const fn with_alpha([r, g, b]: [u8; 3], alpha: u8) -> [u8; 4] {
    [r, g, b, alpha]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reverse_dim_and_bright_bold_resolve_in_display_order() {
        let mut palette = Palette {
            background: [12, 23, 34],
            bold_is_bright: true,
            faint_alpha: 96,
            ..Palette::default()
        };
        palette.ansi[9] = [77, 88, 99];
        let mods = CellModifiers {
            bold: true,
            dim: true,
            reverse: true,
            ..CellModifiers::default()
        };
        assert_eq!(
            palette.resolve_cell(
                Color::Indexed(1),
                Color::Reset,
                Color::Reset,
                mods,
                palette.background,
            ),
            CellColors {
                fg: [12, 23, 34, 96],
                bg: [77, 88, 99, 255],
                underline: [12, 23, 34, 96],
            }
        );
        assert_eq!(
            palette
                .resolve_cell(
                    Color::Indexed(1),
                    Color::Reset,
                    Color::Indexed(232),
                    mods,
                    palette.background,
                )
                .underline,
            [8, 8, 8, 96]
        );
    }

    #[test]
    fn from_host_colors_preserves_policy_flags_and_exact_ansi_slots() {
        let mut base = Palette::dark();
        base.bold_is_bright = true;
        base.faint_alpha = 96;
        let mut ansi = [Color::Rgb(0, 0, 0); 16];
        for index in 0u8..16 {
            ansi[usize::from(index)] = Color::Rgb(index * 10, index * 11, index * 12);
        }
        let host = HostTerminalColors {
            ansi,
            ansi_reported: HostTerminalColors::ALL_ANSI_REPORTED,
            fg: Color::Rgb(205, 214, 244),
            bg: Color::Rgb(30, 30, 46),
            cursor: None,
        };
        let resolved = Palette::from_host_colors(host, &base);
        assert_eq!(resolved.foreground, [205, 214, 244]);
        assert_eq!(resolved.background, [30, 30, 46]);
        assert_eq!(resolved.ansi[4], [40, 44, 48]);
        assert!(resolved.bold_is_bright);
        assert_eq!(resolved.faint_alpha, 96);
    }
}
