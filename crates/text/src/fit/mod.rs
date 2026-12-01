//! Fitting symbols, icons and emoji into the cells they cover.

mod rule;
mod rules;

pub(crate) use rule::{Frame, Ink, Rule};

/// Blocks whose glyphs are drawn larger than a cell by many fonts.
const SYMBOL_BLOCKS: &[(u32, u32)] = &[
    (0x2190, 0x21FF),       // Arrows
    (0x2460, 0x24FF),       // Enclosed Alphanumerics
    (0x2600, 0x26FF),       // Miscellaneous Symbols
    (0x2700, 0x27BF),       // Dingbats
    (0xE000, 0xF8FF),       // Private Use Area
    (0x1F100, 0x1F1FF),     // Enclosed Alphanumeric Supplement
    (0x1F300, 0x1F64F),     // Miscellaneous Symbols and Pictographs, Emoticons
    (0x1F680, 0x1F6FF),     // Transport and Map Symbols
    (0xF0000, 0xFFFFD),     // Supplementary Private Use Area-A
    (0x10_0000, 0x10_FFFD), // Supplementary Private Use Area-B
];

/// How a symbol is fitted, or `None` for a character that is text.
pub(crate) fn symbol_rule(symbol: char) -> Option<&'static Rule> {
    let code = u32::from(symbol);
    let after = rules::RANGES.partition_point(|range| range.0 <= code);
    let nerd_font = after
        .checked_sub(1)
        .and_then(|index| rules::RANGES.get(index))
        .filter(|range| code <= range.1)
        .and_then(|range| rules::RULES.get(usize::from(range.2)));
    nerd_font.or_else(|| {
        SYMBOL_BLOCKS
            .iter()
            .any(|block| (block.0..=block.1).contains(&code))
            .then_some(&Rule::SYMBOL)
    })
}
