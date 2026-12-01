//! Keeping dots and accents apart from their letters at small sizes.
//!
//! `FreeType` 2.14's autohinter moves a mark that comes closer than a pixel to its letter; skrifa's
//! port predates that. This does the same to outlines that are already hinted. Marks attached to the
//! bottom of a letter, such as an ogonek, must not pull the letter out of shape either: those glyphs
//! are fitted like the bare letter. `FreeType` also stretches small tildes; this does not.

use std::collections::HashMap;

use cosmic_text::skrifa::{FontRef, MetadataProvider};
use swash::zeno::{Command, Point};
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::canonical_combining_class;

use crate::outline::Outline;

/// The gap a mark keeps.
const GAP: f32 = 1.0;
/// Outlines are hinted in 64ths of a pixel; adjustments may be off by two of them.
const ROUNDING: f32 = 2.0 / 64.0;

/// Letters whose cedilla is drawn as a comma that does not touch them.
const DETACHED_CEDILLA: [char; 10] = ['Ģ', 'ģ', 'Ķ', 'ķ', 'Ļ', 'ļ', 'Ņ', 'ņ', 'Ŗ', 'ŗ'];

/// The marks a character has that are not attached to its letter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Marks {
    above: Stack,
    below: Stack,
    height: HeightCheck,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stack {
    None,
    One,
    /// Several on top of each other. The one next to the letter decides.
    Several,
}

/// Whether the part that moves must look like an accent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeightCheck {
    Accent,
    /// `!` and `?`, where the tall part moves.
    Any,
}

/// The glyphs with a mark attached below, and the glyphs of their bare letters.
pub(crate) fn letters_by_glyph(font: &FontRef<'_>) -> HashMap<u32, u32> {
    let charmap = font.charmap();
    charmap
        .mappings()
        .filter_map(|(code, glyph)| {
            let letter = letter_of_attached(char::from_u32(code)?)?;
            Some((glyph.to_u32(), charmap.map(letter)?.to_u32()))
        })
        .collect()
}

/// The marks of every glyph of a font that has some.
pub(crate) fn by_glyph(font: &FontRef<'_>) -> HashMap<u32, Marks> {
    font.charmap()
        .mappings()
        .filter_map(|(code, glyph)| {
            let marks = Marks::of(char::from_u32(code)?)?;
            Some((glyph.to_u32(), marks))
        })
        .collect()
}

impl Marks {
    fn of(ch: char) -> Option<Self> {
        let mut marks = Self {
            above: Stack::None,
            below: Stack::None,
            height: HeightCheck::Accent,
        };
        match ch {
            '!' | '?' | '¦' => {
                marks.above = Stack::One;
                marks.height = HeightCheck::Any;
                return Some(marks);
            }
            '¡' | '¿' | 'ª' | 'º' => {
                marks.above = Stack::One;
                return Some(marks);
            }
            _ => {}
        }
        if matches!(ch, 'i' | 'j' | 'і' | 'ј') {
            marks.above = Stack::One;
            return Some(marks);
        }
        if !matches!(u32::from(ch), 0xC0..=0x52F | 0x1E00..=0x1FFF) {
            return None;
        }
        for mark in ch.nfd().skip(1) {
            match canonical_combining_class(mark) {
                220 => marks.below = marks.below.grown(),
                230 => marks.above = marks.above.grown(),
                _ => {}
            }
        }
        if DETACHED_CEDILLA.contains(&ch) {
            marks.below = Stack::One;
        }
        (marks.above != Stack::None || marks.below != Stack::None).then_some(marks)
    }

    /// Moves marks of a hinted outline away from the letter. `x_height` is in pixels.
    pub(crate) fn separate(self, outline: &mut Outline, x_height: f32) {
        let limit = match self.height {
            HeightCheck::Accent => x_height * 2.0 / 3.0,
            HeightCheck::Any => f32::INFINITY,
        };
        separate_above(outline, self.above, limit);
        // Below is above, upside down.
        if self.below != Stack::None {
            flip(outline);
            separate_above(outline, self.below, limit);
            flip(outline);
        }
    }
}

/// The bare letter of a character with a mark attached below it.
fn letter_of_attached(ch: char) -> Option<char> {
    if !matches!(u32::from(ch), 0xC0..=0x24F | 0x1E00..=0x1EFF) || DETACHED_CEDILLA.contains(&ch) {
        return None;
    }
    let mut parts = ch.nfd();
    let letter = parts.next()?;
    parts
        .any(|mark| canonical_combining_class(mark) == 202)
        .then_some(letter)
}

/// How hinting moves the heights of a glyph, to move another one the same way.
pub(crate) struct VerticalFit {
    /// Heights before and after, ascending.
    heights: Vec<(f32, f32)>,
}

impl VerticalFit {
    /// Compares a glyph drawn with and without hinting. `None` when they have different points.
    pub(crate) fn measure(plain: &mut Outline, hinted: &mut Outline) -> Option<Self> {
        let heights = |outline: &mut Outline| -> Vec<f32> {
            outline
                .commands
                .iter_mut()
                .flat_map(|command| points(command).map(|point| point.y))
                .collect()
        };
        let (plain, hinted) = (heights(plain), heights(hinted));
        if plain.len() != hinted.len() || plain.is_empty() {
            return None;
        }
        let mut pairs: Vec<_> = plain.into_iter().zip(hinted).collect();
        pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
        // Points at one height may be moved slightly differently: take their middle.
        let mut heights: Vec<(f32, f32)> = Vec::new();
        let mut rest = pairs.as_slice();
        while let Some(first) = rest.first() {
            let count = rest.partition_point(|pair| pair.0 - first.0 < 1.0 / 64.0);
            let mut moved: Vec<f32> = rest[..count].iter().map(|pair| pair.1).collect();
            moved.sort_by(f32::total_cmp);
            heights.push((first.0, moved[count / 2]));
            rest = &rest[count..];
        }
        Some(Self { heights })
    }

    /// Moves an unhinted outline. What is above the measured glyph keeps its shape, and what hangs
    /// below it ends on a whole pixel.
    pub(crate) fn apply(&self, outline: &mut Outline) {
        let lowest = contours(outline)
            .iter()
            .map(|contour| contour.bottom)
            .fold(f32::INFINITY, f32::min);
        let (from, to) = self.heights.first().copied().unwrap_or_default();
        let tail = from - lowest;
        let stretch = if tail > 0.5 {
            ((to - (to - tail).round()) / tail).max(0.5)
        } else {
            1.0
        };
        for command in &mut outline.commands {
            for point in points(command) {
                point.y = if point.y < from {
                    to - (from - point.y) * stretch
                } else {
                    self.at(point.y)
                };
            }
        }
    }

    fn at(&self, height: f32) -> f32 {
        let after = self.heights.partition_point(|pair| pair.0 <= height);
        let below = after.checked_sub(1).map(|index| self.heights[index]);
        match (below, self.heights.get(after)) {
            (Some(below), Some(above)) => {
                below.1 + (height - below.0) * (above.1 - below.1) / (above.0 - below.0)
            }
            (Some(end), None) => end.1 + height - end.0,
            (None, Some(end)) => end.1 + height - end.0,
            (None, None) => height,
        }
    }
}

impl Stack {
    fn grown(self) -> Self {
        match self {
            Self::None => Self::One,
            Self::One | Self::Several => Self::Several,
        }
    }
}

/// The box around a contour's points, control points included.
#[derive(Debug, Clone, Copy)]
struct Contour {
    left: f32,
    right: f32,
    bottom: f32,
    top: f32,
}

fn separate_above(outline: &mut Outline, stack: Stack, height_limit: f32) {
    let contours = contours(outline);
    let Some(highest) = highest(&contours) else {
        return;
    };
    let mark = match stack {
        Stack::None => return,
        Stack::One => highest,
        Stack::Several => match next_to_highest(&contours, highest) {
            Some(mark) => mark,
            None => return,
        },
    };
    let others = || {
        contours
            .iter()
            .enumerate()
            .filter(|(index, _)| *index != mark)
            .map(|(_, contour)| contour)
    };
    let mark = contours[mark];
    let height = mark.top - mark.bottom;
    let left = others()
        .map(|other| other.left)
        .fold(f32::INFINITY, f32::min);
    let right = others()
        .map(|other| other.right)
        .fold(f32::NEG_INFINITY, f32::max);
    let overlaps = mark.left <= right && mark.right >= left;
    if !overlaps || height > height_limit {
        return;
    }
    // A contour that starts inside the mark is part of it.
    let gap = others()
        .filter(|other| other.bottom < mark.bottom)
        .map(|other| mark.bottom - other.top)
        .fold(GAP, f32::min);
    let shift = GAP - gap;
    if shift <= 0.0 || shift > 1.0 + ROUNDING {
        return;
    }
    // Everything at the mark's height or above moves with it, such as the second dot of `ä`.
    let floor = mark.bottom - height / 8.0;
    let mut index = 0;
    let mut started = false;
    for command in &mut outline.commands {
        if matches!(command, Command::MoveTo(_)) {
            index += usize::from(started);
            started = true;
        }
        if contours
            .get(index)
            .is_some_and(|contour| contour.bottom > floor)
        {
            for point in points(command) {
                point.y += shift;
            }
        }
    }
}

fn contours(outline: &mut Outline) -> Vec<Contour> {
    let mut contours = Vec::new();
    for command in &mut outline.commands {
        if matches!(command, Command::MoveTo(_)) {
            contours.push(Contour {
                left: f32::INFINITY,
                right: f32::NEG_INFINITY,
                bottom: f32::INFINITY,
                top: f32::NEG_INFINITY,
            });
        }
        let Some(contour) = contours.last_mut() else {
            continue;
        };
        for point in points(command) {
            contour.left = contour.left.min(point.x);
            contour.right = contour.right.max(point.x);
            contour.bottom = contour.bottom.min(point.y);
            contour.top = contour.top.max(point.y);
        }
    }
    contours
}

/// The contour that reaches highest, and of those the smallest.
fn highest(contours: &[Contour]) -> Option<usize> {
    if contours.len() < 2 {
        return None;
    }
    let order = |contour: &Contour| (contour.top, contour.bottom);
    (0..contours.len()).max_by(|a, b| {
        order(&contours[*a])
            .partial_cmp(&order(&contours[*b]))
            .unwrap_or(std::cmp::Ordering::Equal)
    })
}

fn next_to_highest(contours: &[Contour], highest: usize) -> Option<usize> {
    let floor = contours[highest].bottom;
    (0..contours.len())
        .filter(|index| contours.len() > 2 && *index != highest && contours[*index].bottom < floor)
        .max_by(|a, b| contours[*a].top.total_cmp(&contours[*b].top))
}

fn flip(outline: &mut Outline) {
    for command in &mut outline.commands {
        for point in points(command) {
            point.y = -point.y;
        }
    }
}

fn points(command: &mut Command) -> impl Iterator<Item = &mut Point> {
    let points = match command {
        Command::MoveTo(a) | Command::LineTo(a) => [Some(a), None, None],
        Command::QuadTo(a, b) => [Some(a), Some(b), None],
        Command::CurveTo(a, b, c) => [Some(a), Some(b), Some(c)],
        Command::Close => [None, None, None],
    };
    points.into_iter().flatten()
}
