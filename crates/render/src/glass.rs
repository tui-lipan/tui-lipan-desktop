//! Glass: panels that mix with the backgrounds below them.
//!
//! Glass shows the backgrounds of the surfaces below, never their text, images or shadows, so what
//! is written on it stays readable. The result is therefore not a blend over the pixels already
//! drawn: it is worked out here from the runs below and drawn as solid pieces that do not overlap.
//!
//! Colors mix in encoded sRGB, as backdrops do and as tui-lipan mixes them in a terminal. Mixed in
//! linear light, a dark panel over a bright pane would come out far lighter than its app chose.

use crate::{
    area::Area,
    blend, layout,
    scene::{Rgba, Scene},
};

/// A color over whatever is below it.
#[derive(Clone, Copy)]
struct Pane {
    color: Rgba,
    /// How much of what is below the color hides, in 0 to 1.
    coverage: f32,
}

/// The color of glass run `color` of `scene.surfaces[surface]` over `area`, in pieces that cover it
/// without overlapping.
///
/// Rounded corners of a surface below are taken as square: under glass they differ by a few faint
/// pixels.
pub(crate) fn resolve(
    scene: &Scene,
    surface: usize,
    area: Area,
    color: Rgba,
    coverage: u8,
    emit: &mut dyn FnMut(Area, Rgba),
) {
    let pane = Pane {
        color: blend::apply_backdrops(scene, Some(surface), color),
        coverage: f32::from(coverage) / 255.0,
    };
    below(scene, surface, area, &mut vec![pane], emit);
}

/// The color of glass at one pixel.
pub(crate) fn at(scene: &Scene, surface: usize, x: i32, y: i32, color: Rgba, coverage: u8) -> Rgba {
    let mut found = color;
    resolve(
        scene,
        surface,
        Area::at(x, y, 1, 1),
        color,
        coverage,
        &mut |_, color| found = color,
    );
    found
}

/// Emits what the surfaces below `surface` show in `area`, seen through `panes`, topmost first.
fn below(
    scene: &Scene,
    surface: usize,
    area: Area,
    panes: &mut Vec<Pane>,
    emit: &mut dyn FnMut(Area, Rgba),
) {
    let window_alpha = scene.background.0[3];
    let mut open = vec![area];
    for (index, lower) in scene.surfaces.iter().enumerate().take(surface).rev() {
        let clip = Area::from(lower.clip).intersect(area);
        let opacity = layout::opacity(lower);
        if clip.is_empty() || opacity <= 0.0 {
            continue;
        }
        for row in layout::rows_within(lower, clip, &scene.metrics) {
            for run in &lower.rows[row].backgrounds {
                let covered =
                    layout::cells(lower, row, &run.columns, &scene.metrics).intersect(clip);
                if covered.is_empty() || !open.iter().any(|piece| piece.intersects(covered)) {
                    continue;
                }
                let mut color = blend::apply_backdrops(scene, Some(index), run.color);
                let own = match run.glass {
                    Some(coverage) => coverage,
                    // In the window background's alpha it replaces what is below, keeping it.
                    None if color.0[3] == window_alpha => u8::MAX,
                    None => std::mem::replace(&mut color.0[3], u8::MAX),
                };
                let pane = Pane {
                    color,
                    coverage: f32::from(own) / 255.0 * opacity,
                };
                let mut rest = Vec::with_capacity(open.len());
                for piece in open {
                    let under = piece.intersect(covered);
                    if under.is_empty() {
                        rest.push(piece);
                        continue;
                    }
                    rest.extend(piece.minus(covered));
                    if pane.coverage >= 1.0 {
                        emit(under, through(panes, color));
                    } else {
                        panes.push(pane);
                        below(scene, index, under, panes, emit);
                        panes.pop();
                    }
                }
                open = rest;
                if open.is_empty() {
                    return;
                }
            }
        }
    }
    let window = blend::apply_backdrops(scene, None, scene.background);
    for piece in open {
        emit(piece, through(panes, window));
    }
}

fn through(panes: &[Pane], color: Rgba) -> Rgba {
    (panes.iter().rev()).fold(color, |below, pane| mix(below, pane.color, pane.coverage))
}

/// `coverage` of `top` and the rest of `bottom`, each weighted by its alpha.
fn mix(bottom: Rgba, top: Rgba, coverage: f32) -> Rgba {
    let over = f32::from(top.0[3]) * coverage;
    let under = f32::from(bottom.0[3]) * (1.0 - coverage);
    let alpha = over + under;
    if alpha <= 0.0 {
        return Rgba([0; 4]);
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a float cast saturates"
    )]
    let channel = |index: usize| {
        let mixed = f32::from(top.0[index]) * over + f32::from(bottom.0[index]) * under;
        (mixed / alpha).round() as u8
    };
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a float cast saturates"
    )]
    let alpha = alpha.round() as u8;
    Rgba([channel(0), channel(1), channel(2), alpha])
}
