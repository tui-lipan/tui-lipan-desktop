//! Tildes keep the shape the font gives them, tall enough that the wave is visible.

use swash::zeno::{Command, Point};

use super::VerticalScale;
use super::contour::Contour;

/// Tildes lower than this are centered on the grid, others stand on it.
pub(super) const SMALL: f32 = 3.0;

pub(super) fn refit(contours: &mut [Contour], plain: &[Contour], scale: VerticalScale) {
    let Some(index) = super::separate::highest(plain) else {
        return;
    };
    let mut tilde = plain[index].clone();
    tilde.map_heights(|height| height * scale.factor);
    let extent = tilde.extent();
    let height = extent.height();
    if height <= 0.0 {
        return;
    }
    let target = (sixtyfourths(wave(&tilde)) + 1.0).max(sixtyfourths(height));
    // The bottom goes on a pixel edge, or the center when the tilde is small.
    let mut bottom = sixtyfourths(extent.bottom).round();
    if target < SMALL {
        bottom += recentering(target);
    }
    tilde.map_heights(|y| bottom + (y - extent.bottom) * target / height);
    contours[index] = tilde;
}

/// What centers a small tilde of a height on the pixel grid.
pub(super) fn recentering(height: f32) -> f32 {
    ((height.round() - height) * 32.0).trunc() / 64.0
}

/// Hinting measures in 64ths of a pixel.
fn sixtyfourths(length: f32) -> f32 {
    (length * 64.0).round() / 64.0
}

/// How far the two bends of a wave are apart from its ends: the smaller of both, or zero when they
/// cannot be told.
fn wave(tilde: &Contour) -> f32 {
    let extent = tilde.extent();
    let bends = bends(tilde);
    let least = extent.height() / 8.0;
    let wave = bends
        .iter()
        .filter(|bend| bend.y > extent.bottom && bend.y < extent.top)
        .map(|bend| match bend.side {
            Side::Valley => bend.y - extent.bottom,
            Side::Hill => extent.top - bend.y,
        })
        .filter(|distance| *distance >= least)
        .fold(f32::INFINITY, f32::min);
    if wave.is_finite() { wave } else { 0.0 }
}

struct Bend {
    y: f32,
    side: Side,
}

enum Side {
    Valley,
    Hill,
}

/// The smooth turning points of a contour.
fn bends(contour: &Contour) -> Vec<Bend> {
    let mut curves: Vec<[Point; 4]> = Vec::new();
    let mut from = Point::default();
    for command in &contour.commands {
        match *command {
            Command::MoveTo(to) => from = to,
            Command::LineTo(to) => {
                curves.push([from, from, to, to]);
                from = to;
            }
            Command::QuadTo(a, to) => {
                curves.push([from, a, a, to]);
                from = to;
            }
            Command::CurveTo(a, b, to) => {
                curves.push([from, a, b, to]);
                from = to;
            }
            Command::Close => {}
        }
    }
    let level = |a: f32, b: f32| (a - b).abs() < 1.0 / 64.0;
    (0..curves.len())
        .filter_map(|index| {
            let [before, _, arriving, at] = curves[index];
            let [_, leaving, _, after] = curves[(index + 1) % curves.len()];
            let smooth = level(arriving.y, at.y) && level(leaving.y, at.y);
            let side = if before.y > at.y && after.y > at.y {
                Side::Valley
            } else if before.y < at.y && after.y < at.y {
                Side::Hill
            } else {
                return None;
            };
            smooth.then_some(Bend { y: at.y, side })
        })
        .collect()
}
