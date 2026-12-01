//! Which characters need which rules.

use std::collections::HashMap;

use cosmic_text::skrifa::{FontRef, GlyphId, MetadataProvider};
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::canonical_combining_class;

/// Letters whose cedilla is drawn as a comma that does not touch them.
const DETACHED_CEDILLA: [char; 10] = ['Ģ', 'ģ', 'Ķ', 'ķ', 'Ļ', 'ļ', 'Ņ', 'ņ', 'Ŗ', 'ŗ'];
/// Letters whose caron is drawn as an apostrophe beside them.
const CARON_BESIDE: [char; 4] = ['ď', 'Ľ', 'ľ', 'ť'];
/// Letters with a dot that Unicode does not decompose into one.
const DOTTED: [char; 12] = ['i', 'j', 'ĳ', 'ǆ', 'ǅ', 'Ǆ', 'ǈ', 'ǉ', 'ǋ', 'ǌ', 'і', 'ј'];
const TILDE: char = '\u{303}';
/// Combining classes.
const ATTACHED_BELOW: u8 = 202;
const BELOW: u8 = 220;
const ABOVE: u8 = 230;

/// What a glyph with marks needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Recipe {
    pub(super) above: Stack,
    pub(super) below: Stack,
    pub(super) height: HeightCheck,
    /// The topmost mark is a tilde.
    pub(super) tilde: bool,
    /// The glyph that tells how to fit the letter, when the marks would put hinting off.
    pub(crate) letter: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Stack {
    None,
    One,
    /// Several on top of each other. The one next to the letter decides.
    Several,
}

/// Whether the part that moves must look like an accent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HeightCheck {
    Accent,
    /// `!` and `?`, where the tall part moves.
    Any,
}

/// The recipes of a font's glyphs.
pub(crate) fn recipes(font: &FontRef<'_>) -> HashMap<u32, Recipe> {
    let charmap = font.charmap();
    charmap
        .mappings()
        .filter_map(|(code, glyph)| {
            let ch = char::from_u32(code)?;
            let mut recipe = recipe(ch)?;
            recipe.letter = fitted_like(ch)
                .and_then(|letter| charmap.map(letter))
                .map(GlyphId::to_u32);
            Some((glyph.to_u32(), recipe))
        })
        .collect()
}

fn recipe(ch: char) -> Option<Recipe> {
    let mut recipe = Recipe {
        above: Stack::None,
        below: Stack::None,
        height: HeightCheck::Accent,
        tilde: false,
        letter: None,
    };
    if matches!(ch, '!' | '?' | '¦') {
        recipe.above = Stack::One;
        recipe.height = HeightCheck::Any;
        return Some(recipe);
    }
    if matches!(ch, '¡' | '¿' | 'ª' | 'º') || DOTTED.contains(&ch) {
        recipe.above = Stack::One;
        return Some(recipe);
    }
    if !has_marks(ch) || CARON_BESIDE.contains(&ch) {
        return None;
    }
    let mut parts = ch.nfd();
    let letter = parts.next()?;
    let marks: Vec<char> = parts.collect();
    for &mark in &marks {
        match canonical_combining_class(mark) {
            BELOW => recipe.below = recipe.below.grown(),
            ABOVE => {
                recipe.above = recipe.above.grown();
                recipe.tilde = mark == TILDE;
            }
            _ => {}
        }
    }
    if DETACHED_CEDILLA.contains(&ch) {
        // On ģ it is turned around and put on top.
        match ch {
            'ģ' => recipe.above = Stack::One,
            _ => recipe.below = Stack::One,
        }
    }
    if recipe.above == Stack::None && matches!(letter, 'i' | 'j') {
        recipe.above = Stack::One;
    }
    let plain = recipe.above == Stack::None && recipe.below == Stack::None;
    (!plain || fitted_like(ch).is_some()).then_some(recipe)
}

/// The character whose hinting a character's letter follows: itself without the marks that must not
/// influence it.
fn fitted_like(ch: char) -> Option<char> {
    if !has_marks(ch) || DETACHED_CEDILLA.contains(&ch) {
        return None;
    }
    let parts: Vec<char> = ch.nfd().collect();
    let ignored = |part: char| part == TILDE || canonical_combining_class(part) == ATTACHED_BELOW;
    if !parts.iter().any(|part| ignored(*part)) {
        return None;
    }
    let mut kept = parts.into_iter().filter(|part| !ignored(*part)).nfc();
    let letter = kept.next()?;
    kept.next().is_none().then_some(letter)
}

/// Latin, Greek and Cyrillic, where decompositions are letters and marks.
fn has_marks(ch: char) -> bool {
    matches!(u32::from(ch), 0xC0..=0x52F | 0x1E00..=0x1FFF)
}

impl Stack {
    fn grown(self) -> Self {
        match self {
            Self::None => Self::One,
            Self::One | Self::Several => Self::Several,
        }
    }
}
