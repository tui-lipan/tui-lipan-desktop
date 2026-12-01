use tui_lipan::capture::{CapturedCell, CapturedFrame};
use unicode_width::UnicodeWidthStr;

pub(crate) struct CellSpan<'a> {
    pub column: u16,
    pub width: u8,
    pub symbol: &'a str,
    pub cell: &'a CapturedCell,
}

/// Recover the same two-column spans that tui-lipan uses to print a capture to a terminal.
/// Captured frames store a symbol in each cell but have no explicit width field.
pub(crate) fn spans(row: &[CapturedCell]) -> impl Iterator<Item = CellSpan<'_>> {
    let mut column = 0;
    std::iter::from_fn(move || {
        let cell = row.get(column)?;
        let ch_width = cell.symbol.width();
        let wide = ch_width >= 2 && column + 1 < row.len();
        let width = if wide { 2 } else { 1 };
        let symbol = if cell.symbol.is_empty() || (ch_width > 1 && !wide) {
            " "
        } else {
            &cell.symbol
        };
        let pos = u16::try_from(column).ok()?;
        column += usize::from(width);
        Some(CellSpan {
            column: pos,
            width,
            symbol,
            cell,
        })
    })
}

pub(crate) fn changed_rows<'a>(
    previous: &'a CapturedFrame,
    current: &'a CapturedFrame,
) -> impl Iterator<Item = u16> + 'a {
    (0..current.height).filter(|&row| previous.row(row) != current.row(row))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tui_lipan::capture::CellModifiers;
    use tui_lipan::style::Color;

    #[test]
    fn covered_cell_is_skipped_and_truncated_wide_cell_is_blank() {
        let row: Vec<_> = ["漢", "!", "e\u{301}", "語"]
            .into_iter()
            .map(|symbol| CapturedCell {
                symbol: symbol.into(),
                fg: Color::Reset,
                bg: Color::Reset,
                underline_color: Color::Reset,
                modifiers: CellModifiers::default(),
            })
            .collect();
        let spans: Vec<_> = spans(&row)
            .map(|span| (span.column, span.width, span.symbol))
            .collect();
        assert_eq!(spans, [(0, 2, "漢"), (2, 1, "e\u{301}"), (3, 1, " ")]);
    }
}
