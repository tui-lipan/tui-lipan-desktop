//! Keeping marks a pixel away from their letter.

use super::contour::{Contour, Extent};
use super::recipe::{HeightCheck, Recipe, Stack};
use super::{VerticalScale, tilde};

/// The gap a mark keeps.
const GAP: f32 = 1.0;
/// Outlines are hinted in 64ths of a pixel; adjustments may be off by two of them.
const ROUNDING: f32 = 2.0 / 64.0;

/// Moves marks of a hinted glyph away from the letter.
pub(super) fn apart(contours: &mut [Contour], recipe: &Recipe, scale: VerticalScale) {
    let limit = match recipe.height {
        HeightCheck::Accent => scale.x_height * 2.0 / 3.0,
        HeightCheck::Any => f32::INFINITY,
    };
    lift(contours, recipe.above, recipe.tilde, limit);
    // Below is above, upside down.
    if recipe.below != Stack::None {
        flip(contours);
        lift(contours, recipe.below, false, limit);
        flip(contours);
    }
}

fn lift(contours: &mut [Contour], stack: Stack, tilde: bool, height_limit: f32) {
    let extents: Vec<Extent> = contours.iter().map(Contour::extent).collect();
    let mark = match stack {
        Stack::None => None,
        Stack::One => highest(contours),
        Stack::Several => highest(contours).and_then(|highest| next_to(&extents, highest)),
    };
    let Some(mark) = mark else {
        return;
    };
    let others = || {
        let others = extents.iter().enumerate();
        others
            .filter(move |(index, _)| *index != mark)
            .map(|(_, extent)| extent)
    };
    let mark = extents[mark];
    let left = others()
        .map(|other| other.left)
        .fold(f32::INFINITY, f32::min);
    let right = others()
        .map(|other| other.right)
        .fold(f32::NEG_INFINITY, f32::max);
    let overlaps = mark.left <= right && mark.right >= left;
    if !overlaps || mark.height() > height_limit {
        return;
    }
    // A contour that starts inside the mark is part of it.
    let gap = others()
        .filter(|other| other.bottom < mark.bottom)
        .map(|other| mark.bottom - other.top)
        .fold(GAP, f32::min);
    let shift = GAP - gap;
    // A small tilde on top is centered again when what is below it ends on a pixel edge.
    let recenter = match (stack, highest(contours)) {
        (_, Some(top)) if tilde && extents[top].height() < tilde::SMALL => {
            let edge = match stack {
                Stack::Several => mark.top + shift,
                _ => mark.bottom + shift,
            };
            let on_edge = (edge - edge.round()).abs() < 1.0 / 128.0;
            tilde::recentering(if on_edge { extents[top].height() } else { 0.0 })
        }
        _ => 0.0,
    };
    let (total, recenter) = match stack {
        Stack::Several => (shift, recenter),
        _ => (shift + recenter, 0.0),
    };
    let range = -ROUNDING..=1.0 + ROUNDING;
    if total == 0.0 || !(range.contains(&total) || range.contains(&shift)) {
        return;
    }
    // Everything at the mark's height or above moves with it, such as the second dot of `ä`.
    let floor = mark.bottom - mark.height() / 8.0;
    for (contour, extent) in contours.iter_mut().zip(&extents) {
        if extent.bottom > floor {
            let above_mark = extent.bottom > floor + mark.height();
            let shift = shift + if above_mark { recenter } else { 0.0 };
            contour.map_heights(|y| y + shift);
        }
    }
}

/// The contour that reaches highest, and of those the smallest.
pub(super) fn highest(contours: &[Contour]) -> Option<usize> {
    if contours.len() < 2 {
        return None;
    }
    let extents: Vec<Extent> = contours.iter().map(Contour::extent).collect();
    (0..extents.len()).max_by(|a, b| {
        let (a, b) = (extents[*a], extents[*b]);
        a.top.total_cmp(&b.top).then(a.bottom.total_cmp(&b.bottom))
    })
}

/// The highest contour below the topmost one.
fn next_to(extents: &[Extent], highest: usize) -> Option<usize> {
    let floor = extents[highest].bottom;
    (0..extents.len())
        .filter(|index| extents.len() > 2 && *index != highest && extents[*index].bottom < floor)
        .max_by(|a, b| extents[*a].top.total_cmp(&extents[*b].top))
}

fn flip(contours: &mut [Contour]) {
    for contour in contours {
        contour.map_heights(|y| -y);
    }
}
