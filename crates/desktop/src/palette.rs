use tui_lipan::capture::CapturedCell;
use tui_lipan::style::Color;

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

/// Colors the host uses for a captured frame's symbolic terminal colors.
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
        Self {
            foreground: [229, 229, 229],
            background: [0, 0, 0],
            ansi: ANSI.map(|color| color.to_rgb().map_or([0; 3], |(r, g, b)| [r, g, b])),
            bold_is_bright: false,
            faint_alpha: 128,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CellColors {
    pub fg: [u8; 4],
    pub bg: [u8; 4],
    pub underline: [u8; 4],
}

impl Palette {
    pub(crate) fn resolve(&self, color: Color, fallback: [u8; 3], brighten: bool) -> [u8; 3] {
        let index = match color {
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

    pub(crate) fn cell(&self, cell: &CapturedCell) -> CellColors {
        let mods = &cell.modifiers;
        let mut fg = self.resolve(cell.fg, self.foreground, self.bold_is_bright && mods.bold);
        let mut bg = self.resolve(cell.bg, self.background, false);
        if mods.reverse {
            std::mem::swap(&mut fg, &mut bg);
        }
        let underline = self.resolve(cell.underline_color, fg, false);
        let alpha = if mods.dim { self.faint_alpha } else { 255 };
        CellColors {
            fg: with_alpha(fg, alpha),
            bg: with_alpha(bg, 255),
            underline: with_alpha(underline, alpha),
        }
    }
}

pub(crate) const fn with_alpha([r, g, b]: [u8; 3], alpha: u8) -> [u8; 4] {
    [r, g, b, alpha]
}

#[cfg(test)]
mod tests {
    use super::*;
    use tui_lipan::capture::CellModifiers;

    #[test]
    fn reverse_dim_and_bright_bold_resolve_in_display_order() {
        let mut palette = Palette {
            background: [12, 23, 34],
            bold_is_bright: true,
            faint_alpha: 96,
            ..Palette::default()
        };
        palette.ansi[9] = [77, 88, 99];
        let mut cell = CapturedCell {
            symbol: String::from("a"),
            fg: Color::Indexed(1),
            bg: Color::Reset,
            underline_color: Color::Reset,
            modifiers: CellModifiers {
                bold: true,
                dim: true,
                reverse: true,
                ..CellModifiers::default()
            },
        };
        assert_eq!(
            palette.cell(&cell),
            CellColors {
                fg: [12, 23, 34, 96],
                bg: [77, 88, 99, 255],
                underline: [12, 23, 34, 96],
            }
        );
        cell.underline_color = Color::Indexed(232);
        assert_eq!(palette.cell(&cell).underline, [8, 8, 8, 96]);
    }
}
