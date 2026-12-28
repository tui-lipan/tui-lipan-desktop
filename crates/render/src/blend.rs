//! The color space everything is blended in.
//!
//! Blending happens in linear light: targets are sRGB encoded, so the GPU decodes what is there,
//! blends and encodes the result. Coverage (glyph masks, the curly underline) is corrected first, so
//! that text weighs what it would if blended in encoded sRGB. This is Ghostty's `linear-corrected`,
//! its default on Linux, and `corrected` in `cells.wgsl` is the same formula. The other platforms
//! use it too, so text weighs the same everywhere.
//!
//! The correction needs to know what the text is drawn over: the background of the glyph's first
//! cell, down through the surfaces below.

use crate::{
    area::Area,
    glass, layout,
    scene::{BackdropTransform, Rgba, Scene},
};

/// A color being composited, in linear light. Always opaque.
#[derive(Debug, Clone, Copy)]
struct Linear([f32; 3]);

impl Linear {
    fn new(color: Rgba) -> Self {
        let [red, green, blue, _] = color.0;
        Self([red, green, blue].map(|channel| {
            let value = f32::from(channel) / 255.0;
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        }))
    }

    fn under(self, color: Rgba, opacity: f32) -> Self {
        let alpha = f32::from(color.0[3]) / 255.0 * opacity;
        let over = Self::new(color).0;
        Self([0, 1, 2].map(|index| over[index] * alpha + self.0[index] * (1.0 - alpha)))
    }

    fn encode(self) -> Rgba {
        let [red, green, blue] = self.0.map(|value| {
            let value = if value <= 0.003_130_8 {
                value * 12.92
            } else {
                value.powf(1.0 / 2.4) * 1.055 - 0.055
            };
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "a float cast saturates"
            )]
            let byte = (value * 255.0).round() as u8;
            byte
        });
        Rgba([red, green, blue, u8::MAX])
    }
}

/// `top` over an opaque `bottom`.
pub(crate) fn over(bottom: Rgba, top: Rgba) -> Rgba {
    match top.0[3] {
        0 => bottom,
        u8::MAX => top,
        _ => Linear::new(bottom).under(top, 1.0).encode(),
    }
}

/// Every backdrop transform above `surface` in back-to-front order.
pub(crate) fn backdrops_above(scene: &Scene, surface: usize) -> Vec<BackdropTransform> {
    scene
        .surfaces
        .get(surface.saturating_add(1)..)
        .unwrap_or(&[])
        .iter()
        .filter_map(|above| above.backdrop)
        .collect()
}

/// Apply `backdrops` in back-to-front order to `color`.
pub(crate) fn apply_backdrop_list(backdrops: &[BackdropTransform], mut color: Rgba) -> Rgba {
    for &backdrop in backdrops {
        color = backdrop.apply(color);
    }
    color
}

/// Apply every backdrop transform above `surface` (`None` for the window background below all
/// surfaces) in back-to-front order.
pub(crate) fn apply_backdrops(scene: &Scene, surface: Option<usize>, mut color: Rgba) -> Rgba {
    let start = surface.map_or(0, |index| index.saturating_add(1));
    for above in scene.surfaces.get(start..).unwrap_or(&[]) {
        if let Some(backdrop) = above.backdrop {
            color = backdrop.apply(color);
        }
    }
    color
}

/// Apply every backdrop transform above `surface` that reaches text, back to front.
pub(crate) fn apply_text_backdrops(scene: &Scene, surface: usize, mut color: Rgba) -> Rgba {
    for above in scene
        .surfaces
        .get(surface.saturating_add(1)..)
        .unwrap_or(&[])
    {
        if above.backdrop_text
            && let Some(backdrop) = above.backdrop
        {
            color = backdrop.apply(color);
        }
    }
    color
}

/// What text in a cell of `scene.surfaces[surface]` is drawn over.
pub(crate) fn background(scene: &Scene, surface: usize, row: usize, column: u16) -> Rgba {
    let Some(top) = scene.surfaces.get(surface) else {
        return apply_backdrops(scene, None, scene.background);
    };
    let own = top.rows.get(row).and_then(|row| row.background(column));
    if let Some(run) = own
        && run.glass.is_none()
        && (run.color.0[3] == u8::MAX
            || (scene.background.0[3] < u8::MAX && run.color.0[3] == scene.background.0[3]))
    {
        return apply_backdrops(scene, Some(surface), run.color);
    }
    let cell = layout::cells(
        top,
        row,
        &(column..column.saturating_add(1)),
        &scene.metrics,
    );
    let x = i32::midpoint(cell.left, cell.right);
    let y = i32::midpoint(cell.top, cell.bottom);
    if let Some(run) = own
        && let Some(coverage) = run.glass
    {
        return glass::at(scene, surface, x, y, run.color, coverage);
    }
    let below = lower_layers(scene, surface, x, y);
    own.map_or(below, |run| {
        below.under(apply_backdrops(scene, Some(surface), run.color), 1.0)
    })
    .encode()
}

pub(crate) fn low_contrast(a: Rgba, b: Rgba) -> bool {
    let luminance = |color| {
        let [r, g, b] = Linear::new(color).0;
        0.2126 * r + 0.7152 * g + 0.0722 * b + 0.05
    };
    let a = luminance(a);
    let b = luminance(b);
    a.max(b) < 4.5 * a.min(b)
}

pub(crate) fn beneath(scene: &Scene, surface: usize, x: i32, y: i32) -> Rgba {
    lower_layers(scene, surface, x, y).encode()
}

fn lower_layers(scene: &Scene, surface: usize, x: i32, y: i32) -> Linear {
    let mut below = Linear::new(apply_backdrops(scene, None, scene.background));
    for (index, lower) in scene.surfaces.iter().enumerate().take(surface) {
        if !Area::from(lower.clip).contains(x, y) {
            continue;
        }
        let covering = layout::cell_at(lower, x, y, &scene.metrics)
            .and_then(|(row, column)| lower.rows.get(row)?.background(column));
        if let Some(run) = covering {
            let mut color = match run.glass {
                Some(coverage) => {
                    let mut color = glass::at(scene, index, x, y, run.color, coverage);
                    color.0[3] = u8::MAX;
                    color
                }
                None => apply_backdrops(scene, Some(index), run.color),
            };
            if scene.background.0[3] < u8::MAX && color.0[3] == scene.background.0[3] {
                color.0[3] = u8::MAX;
            }
            below = below.under(color, layout::opacity(lower));
        }
    }
    below
}
