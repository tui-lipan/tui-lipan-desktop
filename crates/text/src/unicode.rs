//! What a grapheme's characters say about how to draw it.

use unicode_properties::UnicodeEmoji;
use unicode_properties::emoji::EmojiStatus;
use unicode_script::{Script, UnicodeScript};

const TEXT_SELECTOR: char = '\u{FE0E}';
const EMOJI_SELECTOR: char = '\u{FE0F}';
const JOINER: char = '\u{200D}';
const KEYCAP: char = '\u{20E3}';

/// Whether a grapheme asks to be drawn as text or as emoji.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Presentation {
    Text,
    Emoji,
}

impl Presentation {
    pub(crate) fn of(grapheme: &str) -> Self {
        let mut chars = grapheme.chars();
        let Some(base) = chars.next() else {
            return Self::Text;
        };
        for ch in chars {
            match ch {
                TEXT_SELECTOR => return Self::Text,
                EMOJI_SELECTOR | KEYCAP => return Self::Emoji,
                JOINER if base.is_emoji_char() && !base.is_ascii() => return Self::Emoji,
                _ => {}
            }
        }
        let by_default = matches!(
            base.emoji_status(),
            EmojiStatus::EmojiPresentation
                | EmojiStatus::EmojiPresentationAndModifierBase
                | EmojiStatus::EmojiPresentationAndEmojiComponent
                | EmojiStatus::EmojiPresentationAndModifierAndEmojiComponent
        );
        let modified = grapheme
            .chars()
            .skip(1)
            .any(|ch| ('\u{1F3FB}'..='\u{1F3FF}').contains(&ch));
        if by_default || modified {
            Self::Emoji
        } else {
            Self::Text
        }
    }
}

/// The single character a grapheme consists of, ignoring a selector that asks for text.
pub(crate) fn single_char(grapheme: &str) -> Option<char> {
    let mut chars = grapheme.chars();
    let first = chars.next()?;
    match chars.next() {
        None => Some(first),
        Some(TEXT_SELECTOR) if chars.next().is_none() => Some(first),
        Some(_) => None,
    }
}

/// Whether nothing is drawn for a grapheme.
pub(crate) fn is_blank(grapheme: &str) -> bool {
    grapheme
        .chars()
        .all(|ch| ch.is_whitespace() || ch.is_control() || is_invisible(ch))
}

/// Characters that change others but have no glyph of their own.
fn is_invisible(ch: char) -> bool {
    matches!(
        ch,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{115F}'..='\u{1160}'
            | '\u{17B4}'..='\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{E0000}'..='\u{E0FFF}'
    )
}

/// Scripts whose letters change shape with their neighbors in other cells.
pub(crate) fn joins(grapheme: &str) -> bool {
    matches!(
        script(grapheme),
        Script::Arabic
            | Script::Syriac
            | Script::Nko
            | Script::Mongolian
            | Script::Mandaic
            | Script::Manichaean
            | Script::Adlam
            | Script::Hanifi_Rohingya
            | Script::Phags_Pa
            | Script::Psalter_Pahlavi
            | Script::Sogdian
    )
}

/// The script of the first character that has one.
pub(crate) fn script(grapheme: &str) -> Script {
    grapheme
        .chars()
        .map(|ch| ch.script())
        .find(|script| !matches!(script, Script::Common | Script::Inherited))
        .unwrap_or(Script::Common)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presentation_follows_selectors_and_sequences() {
        use Presentation::{Emoji, Text};
        let cases = [
            ("❤", Text),
            ("❤\u{FE0F}", Emoji),
            ("😀", Emoji),
            ("😀\u{FE0E}", Text),
            ("1", Text),
            ("1\u{FE0F}\u{20E3}", Emoji),
            ("🇵🇱", Emoji),
            ("☝🏽", Emoji),
            ("👨\u{200D}👩\u{200D}👧", Emoji),
            ("©", Text),
        ];
        for (grapheme, expected) in cases {
            assert_eq!(Presentation::of(grapheme), expected, "{grapheme:?}");
        }
    }
}
