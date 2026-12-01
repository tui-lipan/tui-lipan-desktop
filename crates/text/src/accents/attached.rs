//! Marks grown onto a letter: ogonek, cedilla and horn.
//!
//! The letter is fitted as if the mark were not there. The end of the mark is a stroke that is
//! centered on a pixel row, and what is between the stroke and the letter stretches with them.

use swash::zeno::Command;

use super::contour::{Contour, split};
use super::{Drawn, VerticalScale};
use crate::outline::Outline;

pub(super) fn refit(
    contours: &mut [Contour],
    plain: &[Contour],
    letter: &Drawn,
    scale: VerticalScale,
) {
    let Some(fit) = Fit::of(letter) else {
        return;
    };
    for (contour, plain) in contours.iter_mut().zip(plain) {
        let extent = plain.extent();
        // Marks that have another shape here than in `letter` keep their own hinting.
        if !fit.tops.iter().any(|top| (top - extent.top).abs() < SAME) {
            continue;
        }
        let mut fit = fit.clone();
        if extent.bottom < fit.bottom() - MIN_REACH
            && let Some(stroke) = end_stroke(plain, 1.0)
        {
            fit.extend(stroke, scale);
        }
        if extent.top > fit.top() + MIN_REACH
            && let Some(stroke) = end_stroke(plain, -1.0)
        {
            fit.extend(stroke, scale);
        }
        *contour = plain.clone();
        contour.map_heights(|height| fit.at(height, scale));
    }
}

/// Contours whose tops differ by less are the same part of a letter.
const SAME: f32 = 1.5 / 64.0;
/// How far a contour must reach beyond the letter to be a mark.
const MIN_REACH: f32 = 0.5;

/// Where hinting puts the heights of a letter: before and after, ascending.
#[derive(Clone)]
struct Fit {
    heights: Vec<(f32, f32)>,
    /// The tops of the letter's contours, before.
    tops: Vec<f32>,
    /// The lowest height of the letter, which everything not aligned itself follows.
    anchor: (f32, f32),
}

impl Fit {
    fn of(letter: &Drawn) -> Option<Self> {
        let heights = |outline: &Outline| -> Vec<f32> {
            let contours = split(outline.clone());
            contours.iter().flat_map(Contour::heights).collect()
        };
        let (plain, hinted) = (heights(&letter.plain), heights(&letter.hinted));
        if plain.len() != hinted.len() {
            return None;
        }
        let mut pairs: Vec<_> = plain.into_iter().zip(hinted).collect();
        pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
        // Points at one height may be moved slightly differently: take their middle.
        let mut heights = Vec::new();
        let mut rest = pairs.as_slice();
        while let Some(first) = rest.first() {
            let count = rest.partition_point(|pair| pair.0 - first.0 < 1.0 / 64.0);
            let mut moved: Vec<f32> = rest[..count].iter().map(|pair| pair.1).collect();
            moved.sort_by(f32::total_cmp);
            heights.push((first.0, moved[count / 2]));
            rest = &rest[count..];
        }
        let anchor = *heights.first()?;
        let tops = split(letter.plain.clone())
            .iter()
            .map(|contour| contour.extent().top)
            .collect();
        Some(Self {
            heights,
            tops,
            anchor,
        })
    }

    fn bottom(&self) -> f32 {
        self.heights[0].0
    }

    fn top(&self) -> f32 {
        self.heights[self.heights.len() - 1].0
    }

    /// Adds a stroke beyond the letter.
    fn extend(&mut self, stroke: Stroke, scale: VerticalScale) {
        // Hinting measures in 64ths of a pixel.
        let width = ((stroke.top - stroke.bottom) * scale.factor * 64.0).round() / 64.0;
        let center = f32::midpoint(stroke.top, stroke.bottom) * scale.factor + self.drift(scale);
        let bottom = place_stroke(center, width);
        let ends = [(stroke.bottom, bottom), (stroke.top, bottom + width)];
        let (below, above) = (self.bottom(), self.top());
        self.heights.retain(|pair| {
            !(stroke.bottom..=stroke.top).contains(&pair.0) || (below..=above).contains(&pair.0)
        });
        for end in ends {
            if end.0 < below || end.0 > above {
                let index = self.heights.partition_point(|pair| pair.0 < end.0);
                self.heights.insert(index, end);
            }
        }
    }

    /// How far the letter is moved besides being scaled.
    fn drift(&self, scale: VerticalScale) -> f32 {
        self.anchor.1 - self.anchor.0 * scale.factor
    }

    fn at(&self, height: f32, scale: VerticalScale) -> f32 {
        let after = self.heights.partition_point(|pair| pair.0 <= height);
        let below = after.checked_sub(1).map(|index| self.heights[index]);
        match (below, self.heights.get(after)) {
            (Some(below), Some(above)) => {
                below.1 + (height - below.0) * (above.1 - below.1) / (above.0 - below.0)
            }
            (Some(end), None) | (None, Some(&end)) => end.1 + (height - end.0) * scale.factor,
            (None, None) => height,
        }
    }
}

/// The bottom of a stroke once its center is on the pixel grid.
fn place_stroke(center: f32, width: f32) -> f32 {
    if width >= 1.5 {
        // Wide strokes align one edge, whichever moves them less.
        let low = (center - width / 2.0).round();
        let high = (center + width / 2.0).round() - width;
        let moved = |bottom: f32| (bottom + width / 2.0 - center).abs();
        return if moved(low) < moved(high) { low } else { high };
    }
    // Centers go to the middle of a row, a little off for strokes over a pixel.
    let (up, down) = if width <= 1.0 {
        (0.5, 0.5)
    } else {
        (38.0 / 64.0, 26.0 / 64.0)
    };
    let line = center.round();
    let (low, high) = (line - up, line + down);
    let center = if (center - low).abs() < (center - high).abs() {
        low
    } else {
        high
    };
    center - width / 2.0
}

#[derive(Clone, Copy)]
struct Stroke {
    bottom: f32,
    top: f32,
}

/// The stroke at the bottom of a contour, or at the top when `up` is negative.
fn end_stroke(contour: &Contour, up: f32) -> Option<Stroke> {
    let flat: Vec<f32> = flat_heights(contour).map(|height| height * up).collect();
    let end = contour
        .heights()
        .map(|h| h * up)
        .fold(f32::INFINITY, f32::min);
    // The other side of the stroke is the next height where the contour turns back.
    let side = flat
        .into_iter()
        .filter(|height| *height > end + 2.0 / 64.0)
        .fold(f32::INFINITY, f32::min);
    side.is_finite().then(|| Stroke {
        bottom: (end * up).min(side * up),
        top: (end * up).max(side * up),
    })
}

/// The heights at which a contour runs horizontally or turns around.
fn flat_heights(contour: &Contour) -> impl Iterator<Item = f32> {
    let mut ends = Vec::new();
    let mut directions = Vec::new();
    let mut from = None;
    for command in &contour.commands {
        let (first, last, to) = match *command {
            Command::MoveTo(to) => {
                from = Some(to);
                continue;
            }
            Command::LineTo(to) => (to, from, to),
            Command::QuadTo(a, to) => (a, Some(a), to),
            Command::CurveTo(a, b, to) => (a, Some(b), to),
            Command::Close => continue,
        };
        if let (Some(start), Some(last)) = (from, last) {
            directions.push((first.y - start.y, to.y - last.y));
            ends.push(to.y);
        }
        from = Some(to);
    }
    let count = ends.len();
    (0..count).filter_map(move |index| {
        let arriving = directions[index].1;
        let leaving = directions[(index + 1) % count].0;
        let turns = arriving * leaving <= 0.0;
        turns.then_some(ends[index])
    })
}
