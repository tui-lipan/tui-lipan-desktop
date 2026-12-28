//! Contrast protection for the half of an embedded label outside its panel.
//! Resolve from the retained scene, without fetching textures or reading the GPU.
use crate::{
    area::Area,
    blend, layout,
    scene::{Damage, Label, Outline, Primitive, PrimitiveInk, Scene, Surface, SurfaceId},
};
use std::collections::HashMap;

pub(crate) fn exposed(surface: &Surface, command: &Primitive, scene: &Scene) -> Area {
    let PrimitiveInk::Label(label) = &command.ink else {
        return Area::default();
    };
    if !label.overlay || label.content.glyphs.is_empty() {
        return Area::default();
    }
    let mut bounds =
        layout::shifted(command.clip, layout::origin(surface)).intersect(surface.clip.into());
    let body = layout::surface_box(surface, &scene.metrics);
    if label.footer {
        bounds.top = bounds.top.max(body.bottom);
    } else {
        bounds.bottom = bounds.bottom.min(body.top);
    }
    bounds
}

/// Keep protection until a panel closes, including across grid resizes.
/// This state survives invalidation of the shaped rows and the GPU atlas.
#[derive(Default)]
pub struct LabelProtection {
    held: HashMap<(SurfaceId, bool, usize), Outline>,
}

impl LabelProtection {
    /// Resolve after all lower surfaces and images have been assembled. A
    /// stationary panel may need repainting as content scrolls below.
    pub fn resolve(&mut self, scene: &mut Scene) {
        self.held
            .retain(|(id, _, _), _| scene.surfaces.iter().any(|surface| surface.id == *id));
        for index in 1..scene.surfaces.len() {
            let mut slots = [0usize; 2];
            for j in 0..scene.surfaces[index].primitives.len() {
                let surface = &scene.surfaces[index];
                let command = &surface.primitives[j];
                let PrimitiveInk::Label(label) = &command.ink else {
                    continue;
                };
                if !label.overlay {
                    continue;
                }
                let slot = &mut slots[usize::from(label.footer)];
                let key = (surface.id, label.footer, *slot);
                *slot += 1;
                let held = self.held.get(&key).copied().unwrap_or_default();
                if held == Outline::Detailed && label.outline == held {
                    continue;
                }
                let area = exposed(surface, command, scene);
                let required = if area.is_empty() || held == Outline::Detailed {
                    held
                } else {
                    protection(scene, index, label, area).max(held)
                };
                if required > held {
                    self.held.insert(key, required);
                }
                if required != label.outline {
                    let surface = &mut scene.surfaces[index];
                    if let PrimitiveInk::Label(label) = &mut surface.primitives[j].ink {
                        label.outline = required;
                        surface.damage = Damage::Full;
                    }
                }
            }
        }
    }
}

fn protection(scene: &Scene, index: usize, label: &Label, area: Area) -> Outline {
    let mut required = label.outline;
    for (i, lower) in scene.surfaces.iter().enumerate().take(index).rev() {
        let visible = area.intersect(lower.clip.into());
        if visible.is_empty() || layout::opacity(lower) == 0.0 {
            continue;
        }
        let origin = layout::origin(lower);
        if lower.images.iter().any(|img| {
            layout::shifted(img.dest, origin).intersects(visible)
                && img
                    .visible
                    .iter()
                    .any(|clip| layout::shifted(*clip, origin).intersects(visible))
        }) {
            return Outline::Detailed;
        }
        // A gradient can also arrive as cell runs. Treat several changes
        // across the exposed band as detail without sampling a texture.
        for row in layout::rows_within(lower, visible, &scene.metrics) {
            let mut colors = lower.rows[row]
                .backgrounds
                .iter()
                .filter(|run| {
                    layout::cells(lower, row, &run.columns, &scene.metrics).intersects(visible)
                })
                .map(|run| run.color);
            if let Some(first) = colors.next()
                && let Some(second) = colors.find(|&c| c != first)
                && colors.any(|c| c != first && c != second)
            {
                return Outline::Detailed;
            }
        }
        // A painted fill can hide the cell color. A line disappears with
        // the foreground ink, so it does not force an outline.
        for op in &lower.primitives {
            if let PrimitiveInk::Box {
                stroke: 0.0, color, ..
            } = op.ink
                && layout::shifted(op.clip, origin).intersects(visible)
                && label.content.glyphs.iter().any(|glyph| {
                    blend::low_contrast(
                        blend::apply_text_backdrops(scene, index, glyph.color),
                        blend::apply_backdrops(scene, Some(i), color),
                    )
                })
            {
                required = Outline::Normal;
                break;
            }
        }
    }
    if required == Outline::None {
        for glyph in &label.content.glyphs {
            let origin = layout::origin(&scene.surfaces[index]);
            let x = origin
                .x
                .saturating_add_unsigned(
                    u32::from(glyph.placed.column).saturating_mul(scene.metrics.cell.width),
                )
                .saturating_add(glyph.placed.offset.x);
            let ink = blend::apply_text_backdrops(scene, index, glyph.color);
            for x in [
                x,
                x.saturating_add_unsigned(scene.metrics.cell.width.saturating_sub(1)),
            ] {
                for y in [area.top, area.bottom - 1] {
                    let bg = blend::beneath(scene, index, x, y);
                    if blend::low_contrast(ink, bg) {
                        return Outline::Normal;
                    }
                }
            }
        }
    }
    required
}
