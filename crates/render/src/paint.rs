//! Turns the damaged part of a scene into quads, in paint order.
//!
//! Within a surface: backgrounds, images below text, underlines, glyphs, strikethroughs,
//! ordered primitives, images above text, each for all rows, since ink reaches into neighboring rows; then the cursor. Every
//! quad is clipped to the damage, so a partial redraw paints exactly the pixels a full one would.

use std::ops::Range;

use tui_lipan_desktop_text::{CellMetrics, Fonts, GlyphFormat, PixelOffset};

use crate::{
    area::Area,
    blend,
    damage::{Region, ShownSurface},
    glass,
    glyphs::Sprite,
    gpu::{Batch, Draw, Gpu, Into, Pass, SurfaceBuffers},
    layout,
    quads::{IMAGE_STRIDE, ImageQuad, Paint, Quad, STRIDE},
    scene::{
        Cursor, CursorShape, Decoration, DecorationKind, Glyph, ImagePlane, Rgba, Row, Scene,
        Surface,
    },
};

pub(crate) fn paint(
    gpu: &mut Gpu,
    buffers: &mut SurfaceBuffers,
    target_id: u64,
    fonts: &mut Fonts,
    scene: &Scene,
    shown: &[ShownSurface],
    region: &Region,
) {
    let covers: Vec<Area> = (scene.surfaces.iter())
        .map(|surface| opaque_cover(surface, &scene.metrics, scene.background))
        .collect();
    let batch = std::mem::take(&mut gpu.batch);
    let mut painter = Painter {
        gpu,
        buffers,
        target_id,
        fonts,
        scene,
        batch,
        pass: new_pass(Into::Target, false),
    };
    let translucent = scene.background.0[3] < u8::MAX;
    let background_areas = if translucent {
        // Every damaged pixel not replaced by an upper surface must be overwritten so translucent
        // alpha never accumulates across partial redraws.
        visible_areas(region.areas(), &covers[1.min(covers.len())..])
    } else {
        visible_areas(region.areas(), &covers)
    };
    if !background_areas.is_empty() {
        let fill = blend::apply_backdrops(scene, None, scene.background);
        if translucent {
            for area in background_areas {
                painter.replace(area, area, fill);
            }
        } else {
            let opaque = Rgba([fill.0[0], fill.0[1], fill.0[2], u8::MAX]);
            for area in background_areas {
                painter.fill(area, area, opaque);
            }
        }
    }
    for (index, shown) in shown.iter().enumerate() {
        let areas = visible_areas(region.areas(), &covers[index + 1..]);
        if !areas.is_empty() {
            painter.surface(index, shown, &areas);
        }
    }
    painter.flush();
    // flush cleared the batch, leaving its allocations for the next paint.
    painter.gpu.batch = painter.batch;
    if scene.surfaces.iter().all(|s| !needs_layer(s)) {
        buffers.drop_layer();
    }
}

/// Conservative area completely replaced by `surface` (opaque alpha-255 runs, glass, or translucent
/// window background runs drawn with `Draw::Replace` on non-layered surfaces).
fn opaque_cover(surface: &Surface, metrics: &CellMetrics, window_bg: Rgba) -> Area {
    if layout::opacity(surface) < 1.0
        || layout::corner_radius(surface) > 0.0
        || surface.columns == 0
        || surface.rows.is_empty()
    {
        return Area::default();
    }
    let cw = i64::from(metrics.cell.width);
    let ch = i64::from(metrics.cell.height);
    if cw <= 0 || ch <= 0 {
        return Area::default();
    }
    let origin = layout::origin(surface);
    let surface_area = Area::at(
        origin.x,
        origin.y,
        u32::from(surface.columns).saturating_mul(metrics.cell.width),
        u32::try_from(surface.rows.len())
            .unwrap_or(u32::MAX)
            .saturating_mul(metrics.cell.height),
    );
    let visible = Area::from(surface.clip).intersect(surface_area);
    if visible.is_empty() {
        return Area::default();
    }
    let rel_top = i64::from(visible.top) - i64::from(origin.y);
    let rel_bottom = i64::from(visible.bottom) - i64::from(origin.y);
    let rel_left = i64::from(visible.left) - i64::from(origin.x);
    let rel_right = i64::from(visible.right) - i64::from(origin.x);
    let Ok(first_row) = usize::try_from(rel_top / ch) else {
        return Area::default();
    };
    let last_row = usize::try_from((rel_bottom + ch - 1) / ch)
        .unwrap_or(surface.rows.len())
        .min(surface.rows.len());
    let Ok(first_col) = u16::try_from(rel_left / cw) else {
        return Area::default();
    };
    let last_col = u16::try_from((rel_right + cw - 1) / cw)
        .unwrap_or(surface.columns)
        .min(surface.columns);
    if first_row >= last_row || first_col >= last_col {
        return Area::default();
    }
    if surface.rows[first_row..last_row]
        .iter()
        .all(|row| row_replaces_below(row, first_col, last_col, window_bg))
    {
        visible
    } else {
        Area::default()
    }
}

fn row_replaces_below(row: &Row, start: u16, end: u16, window_bg: Rgba) -> bool {
    let translucent_window = window_bg.0[3] < u8::MAX;
    let mut covered = start;
    for run in &row.backgrounds {
        let replaces = run.glass.is_some()
            || run.color.0[3] == u8::MAX
            || (translucent_window && run.color.0[3] == window_bg.0[3]);
        if !replaces || run.columns.end <= covered {
            continue;
        }
        if run.columns.start > covered {
            return false;
        }
        covered = run.columns.end;
        if covered >= end {
            return true;
        }
    }
    covered >= end
}

/// Subtract opaque covers of higher surfaces from `areas` without fragmenting excessively.
fn visible_areas(areas: &[Area], covers: &[Area]) -> Vec<Area> {
    const MAX_PIECES: usize = 16;
    let mut visible = areas.to_vec();
    for &cover in covers {
        if cover.is_empty() || visible.is_empty() {
            continue;
        }
        let mut next = Vec::with_capacity(visible.len());
        for area in &visible {
            next.extend(area.minus(cover));
        }
        if next.len() > MAX_PIECES {
            break;
        }
        visible = next;
    }
    visible
}

/// Parts of a row, in paint order.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Backgrounds,
    Images(ImagePlane),
    Underlines,
    Glyphs,
    Strikethroughs,
    Primitives,
}

/// The rows of a surface that reach into an area.
struct Ink<'a> {
    index: usize,
    surface: &'a Surface,
    row_areas: &'a [Area],
    clip: Area,
    layered: bool,
    /// Replaces every color, for text inside a block cursor.
    recolor: Option<Recolor>,
}

#[derive(Clone, Copy)]
struct Recolor {
    text: Rgba,
    under: Rgba,
}

impl<'a> Ink<'a> {
    fn replace_fill(&self, alpha: u8) -> Draw {
        if self.layered {
            Draw::ReplaceFillLayer(alpha)
        } else {
            Draw::ReplaceFill(alpha)
        }
    }

    fn rows(&self) -> impl Iterator<Item = (usize, &'a Row)> + use<'a> {
        let clip = self.clip;
        (self.surface.rows.iter().zip(self.row_areas).enumerate())
            .filter(move |(_, (_, area))| area.intersects(clip))
            .map(|(index, (row, _))| (index, row))
    }

    fn under(&self, scene: &Scene, row: usize, column: u16) -> Rgba {
        (self.recolor).map_or_else(
            || blend::background(scene, self.index, row, column),
            |recolor| recolor.under,
        )
    }

    fn color(&self, scene: &Scene, color: Rgba) -> Rgba {
        self.recolor.map_or_else(
            || blend::apply_text_backdrops(scene, self.index, color),
            |recolor| recolor.text,
        )
    }
}

/// Whether `glyph` is painted background on a translucent window: its color carries the window
/// background's alpha, as a background run that replaces what is below does.
fn replaces(window_bg: Rgba, glyph: &Glyph) -> bool {
    window_bg.0[3] < u8::MAX && glyph.color.0[3] == window_bg.0[3]
}

fn needs_layer(surface: &Surface) -> bool {
    let opacity = layout::opacity(surface);
    opacity > 0.0 && (opacity < 1.0 || layout::corner_radius(surface) > 0.0)
}

fn new_pass(into: Into, clear: bool) -> Pass {
    Pass {
        into,
        clear,
        draws: Vec::new(),
    }
}

struct Painter<'a> {
    gpu: &'a mut Gpu,
    buffers: &'a mut SurfaceBuffers,
    target_id: u64,
    fonts: &'a mut Fonts,
    scene: &'a Scene,
    /// Encoded, for the passes of this batch.
    batch: Batch,
    pass: Pass,
}

impl<'a> Painter<'a> {
    fn surface(&mut self, index: usize, shown: &'a ShownSurface, areas: &[Area]) {
        let surface = &self.scene.surfaces[index];
        let opacity = layout::opacity(surface);
        if opacity == 0.0 {
            return;
        }
        let window = Area::of_size(self.scene.size);
        let shadow = layout::shadow(surface, &self.scene.metrics, window);
        let bounds = Area::from(surface.clip);
        let draws_content = areas.iter().any(|area| area.intersects(bounds));
        let draws_shadow = shadow.is_some_and(|s| areas.iter().any(|area| area.intersects(s.area)));
        if !draws_content && !draws_shadow {
            return;
        }
        if let Some(shadow) = shadow
            && draws_shadow
        {
            let color = blend::apply_backdrops(self.scene, Some(index), shadow.color);
            for area in areas {
                let clip = area.intersect(shadow.area);
                if !clip.is_empty() {
                    let quad = Quad {
                        area: clip,
                        color,
                        paint: Paint::Shadow {
                            bounds: shadow.caster,
                            corner_radius: shadow.corner_radius,
                            sigma: shadow.sigma,
                        },
                    };
                    self.push(Draw::Cells, &quad);
                }
            }
        }
        if !draws_content {
            return;
        }
        let layered = needs_layer(surface);
        if layered {
            self.switch(new_pass(Into::Layer, true));
        }
        for part in [
            Part::Backgrounds,
            Part::Images(ImagePlane::BelowText),
            Part::Underlines,
            Part::Glyphs,
            Part::Strikethroughs,
            Part::Primitives,
            Part::Images(ImagePlane::AboveText),
        ] {
            for area in areas {
                let ink = Ink {
                    index,
                    surface,
                    row_areas: &shown.rows,
                    clip: area.intersect(bounds),
                    layered,
                    recolor: None,
                };
                self.part(&ink, part);
            }
        }
        if let Some(cursor) = &self.scene.cursor
            && cursor.surface == surface.id
        {
            for area in areas {
                self.cursor(index, shown, cursor, area.intersect(bounds));
            }
        }
        if layered {
            self.composite_layer(surface, bounds, opacity, areas);
        }
    }

    fn composite_layer(&mut self, surface: &Surface, bounds: Area, opacity: f32, areas: &[Area]) {
        self.switch(new_pass(Into::Target, false));
        let surface_box = layout::surface_box(surface, &self.scene.metrics);
        let corner_radius = layout::corner_radius(surface);
        let translucent = self.scene.background.0[3] < u8::MAX;
        let start = u32::try_from(self.batch.quads.len() as u64 / STRIDE).unwrap_or(u32::MAX);
        for area in areas {
            let area = area.intersect(bounds);
            if !area.is_empty() {
                let quad = Quad {
                    area,
                    color: Rgba([0; 4]),
                    paint: Paint::Layer {
                        opacity,
                        bounds: surface_box,
                        corner_radius,
                    },
                };
                quad.encode(&mut self.batch.quads);
            }
        }
        let end = u32::try_from(self.batch.quads.len() as u64 / STRIDE).unwrap_or(u32::MAX);
        if start < end {
            if translucent {
                self.pass.draws.push((Draw::CompositePunch, start..end));
                self.pass.draws.push((Draw::CompositeAdd, start..end));
            } else {
                self.pass.draws.push((Draw::Composite, start..end));
            }
        }
    }

    fn backgrounds(&mut self, ink: &Ink<'a>) {
        let window_bg = self.scene.background;
        for (index, row) in ink.rows() {
            for run in &row.backgrounds {
                let area = layout::cells(ink.surface, index, &run.columns, &self.scene.metrics)
                    .intersect(ink.clip);
                if area.is_empty() {
                    continue;
                }
                if let Some(coverage) = run.glass {
                    self.glass(ink, area, run.color, coverage);
                    continue;
                }
                let color = blend::apply_backdrops(self.scene, Some(ink.index), run.color);
                if window_bg.0[3] < u8::MAX && run.color.0[3] == window_bg.0[3] {
                    if ink.layered {
                        self.push(
                            Draw::LayerBackground,
                            &Quad {
                                area,
                                color,
                                paint: Paint::Fill,
                            },
                        );
                    } else if ink.index != 0 || run.color != window_bg {
                        self.replace(area, area, color);
                    }
                } else {
                    self.fill(area, area, color);
                }
            }
        }
        if ink.recolor.is_some() || window_bg.0[3] == u8::MAX {
            return;
        }
        // Fill glyphs in the window background's alpha are background too: they replace what is
        // under them by coverage instead of blending over it.
        let draw = ink.replace_fill(window_bg.0[3]);
        for (index, row) in ink.rows() {
            for glyph in row.glyphs.iter().filter(|glyph| replaces(window_bg, glyph)) {
                let Some((area, sprite)) = self.sprite(ink, index, glyph) else {
                    continue;
                };
                if sprite.format != GlyphFormat::Mask {
                    continue;
                }
                let color = blend::apply_backdrops(self.scene, Some(ink.index), glyph.color);
                let under = Rgba([0, 0, 0, u8::MAX]);
                let paint = Paint::Glyph { sprite, under };
                self.push(draw, &Quad { area, color, paint });
            }
        }
    }

    /// Draws a glass run in the solid colors it comes to over the backgrounds below.
    fn glass(&mut self, ink: &Ink<'a>, area: Area, color: Rgba, coverage: u8) {
        let scene = self.scene;
        glass::resolve(
            scene,
            ink.index,
            area,
            color,
            coverage,
            &mut |area, color| {
                if color.0[3] == u8::MAX {
                    self.fill(area, area, color);
                } else if ink.layered {
                    let paint = Paint::Fill;
                    self.push(Draw::LayerBackground, &Quad { area, color, paint });
                } else {
                    self.replace(area, area, color);
                }
            },
        );
    }

    fn part(&mut self, ink: &Ink<'a>, part: Part) {
        if let Part::Images(plane) = part {
            self.images(ink, plane);
            return;
        }
        if part == Part::Primitives {
            self.primitives(ink);
            return;
        }
        if part == Part::Backgrounds {
            self.backgrounds(ink);
            return;
        }
        for (index, row) in ink.rows() {
            match part {
                Part::Underlines | Part::Strikethroughs => {
                    let over = part == Part::Strikethroughs;
                    for decoration in &row.decorations {
                        if over == (decoration.kind == DecorationKind::Strikethrough) {
                            self.decoration(ink, index, decoration);
                        }
                    }
                }
                Part::Glyphs => {
                    // An opaque background run has the same result under every
                    // glyph in its range, including any backdrop transforms.
                    let uniform = match row.backgrounds.as_slice() {
                        [run]
                            if run.glass.is_none()
                                && run.color.0[3] == u8::MAX
                                && !row.glyphs.is_empty() =>
                        {
                            Some((
                                &run.columns,
                                ink.under(self.scene, index, run.columns.start),
                            ))
                        }
                        _ => None,
                    };
                    let window_bg = self.scene.background;
                    for glyph in &row.glyphs {
                        // Drawn with the backgrounds, unless a block cursor recolors it.
                        if ink.recolor.is_none() && replaces(window_bg, glyph) {
                            continue;
                        }
                        self.glyph(ink, index, glyph, uniform);
                    }
                }
                Part::Backgrounds | Part::Images(_) | Part::Primitives => {}
            }
        }
    }

    #[allow(clippy::cast_precision_loss)]
    fn primitives(&mut self, ink: &Ink<'a>) {
        use crate::scene::PrimitiveInk;

        let offset = layout::origin(ink.surface);
        for command in &ink.surface.primitives {
            let clip = layout::shifted(command.clip, offset).intersect(ink.clip);
            if clip.is_empty() {
                continue;
            }
            match &command.ink {
                PrimitiveInk::Text {
                    row,
                    glyphs,
                    background,
                } => {
                    let clipped = Ink { clip, ..*ink };
                    let all = 0..u16::MAX;
                    let uniform = background.filter(|_| ink.recolor.is_none()).map(|bg| {
                        (
                            &all,
                            blend::apply_backdrops(self.scene, Some(ink.index), bg),
                        )
                    });
                    for glyph in glyphs {
                        self.glyph(&clipped, usize::from(*row), glyph, uniform);
                    }
                }
                PrimitiveInk::Box {
                    origin,
                    width,
                    height,
                    radius,
                    stroke,
                    color,
                } => {
                    if ink.recolor.is_some() {
                        continue;
                    }
                    let paint = Paint::Box {
                        x: offset.x as f32 + origin.x,
                        y: offset.y as f32 + origin.y,
                        width: *width,
                        height: *height,
                        radius: *radius,
                        stroke: *stroke,
                    };
                    let color = blend::apply_backdrops(self.scene, Some(ink.index), *color);
                    // Repainting a translucent background must replace the cell underneath.
                    let alpha = self.scene.background.0[3];
                    let draw = if alpha < u8::MAX && color.0[3] == alpha {
                        ink.replace_fill(alpha)
                    } else {
                        Draw::Cells
                    };
                    self.push(
                        draw,
                        &Quad {
                            area: clip,
                            color,
                            paint,
                        },
                    );
                }
            }
        }
    }

    fn images(&mut self, ink: &Ink<'_>, plane: ImagePlane) {
        let origin = layout::origin(ink.surface);
        let placed = ink.surface.images.iter();
        for placement in placed.filter(|placement| placement.plane == plane) {
            let Some(texture) = self.gpu.textures.get(self.target_id, placement.image) else {
                continue;
            };
            let dest = layout::shifted(placement.dest, origin);
            let source = texture.texels(placement.source);
            let mut plain: Vec<Area> = (placement.visible.iter())
                .map(|visible| layout::shifted(*visible, origin).intersect(dest))
                .map(|area| area.intersect(ink.clip))
                .filter(|area| !area.is_empty())
                .collect();
            let mut quads = Vec::new();
            for recolored in &placement.recolored {
                let Some(recolor) = self.gpu.recolors.for_surface(ink.index, recolored.recolor)
                else {
                    continue;
                };
                let within = layout::shifted(recolored.area, origin);
                let mut outside = Vec::with_capacity(plain.len());
                for area in plain {
                    let inside = area.intersect(within);
                    if !inside.is_empty() {
                        quads.push((inside, recolor));
                    }
                    outside.extend(area.minus(within));
                }
                plain = outside;
            }
            let plain_recolor = self.gpu.recolors.plain_for_surface(ink.index);
            quads.extend(plain.into_iter().map(|area| (area, plain_recolor)));
            let quads = quads.into_iter().map(|(area, recolor)| ImageQuad {
                area,
                dest,
                source,
                recolor,
            });
            for quad in quads {
                let index = self.batch.images.len() as u64 / IMAGE_STRIDE;
                quad.encode(&mut self.batch.images);
                self.extend(Draw::Image(placement.image), index);
            }
        }
    }

    fn glyph(
        &mut self,
        ink: &Ink<'_>,
        row: usize,
        glyph: &Glyph,
        uniform: Option<(&Range<u16>, Rgba)>,
    ) {
        if let Some((area, sprite)) = self.sprite(ink, row, glyph) {
            let quad = Quad {
                area,
                color: ink.color(self.scene, glyph.color),
                paint: Paint::Glyph {
                    sprite,
                    under: uniform
                        .filter(|(range, _)| range.contains(&glyph.placed.column))
                        .map_or_else(
                            || ink.under(self.scene, row, glyph.placed.column),
                            |(_, color)| color,
                        ),
                },
            };
            self.push(Draw::Cells, &quad);
        }
    }

    /// Where `glyph` lands inside the ink's clip, and its image in the atlas.
    fn sprite(&mut self, ink: &Ink<'_>, row: usize, glyph: &Glyph) -> Option<(Area, Sprite)> {
        let key = glyph.placed.key;
        let measured = self.gpu.glyphs.measure(self.fonts, key)?;
        let area = layout::glyph(
            ink.surface,
            row,
            glyph,
            measured.extent,
            &self.scene.metrics,
        );
        if !area.intersects(ink.clip) {
            return None;
        }
        let at = PixelOffset {
            x: area.left,
            y: area.top,
        };
        let mut sprite = self.gpu.glyphs.sprite(self.fonts, key, measured, at);
        if sprite.is_err() {
            // What is batched uses every stored glyph. Draw it, so they may be evicted.
            self.flush();
            self.gpu.glyphs.begin();
            sprite = self.gpu.glyphs.sprite(self.fonts, key, measured, at);
        }
        let sprite = sprite.ok().flatten()?;
        Some((area.intersect(ink.clip), sprite))
    }

    fn decoration(&mut self, ink: &Ink<'_>, row: usize, decoration: &Decoration) {
        let metrics = &self.scene.metrics;
        let color = ink.color(self.scene, decoration.color);
        let lines = layout::lines(ink.surface, row, decoration, metrics);
        for line in lines.into_iter().flatten() {
            let start = PixelOffset {
                x: layout::origin(ink.surface).x,
                y: line.top,
            };
            let thickness = metrics.underline_thickness.max(1);
            let paint = match decoration.kind {
                DecorationKind::Underline
                | DecorationKind::DoubleUnderline
                | DecorationKind::Strikethrough => Paint::Fill,
                DecorationKind::DottedUnderline => Paint::Dotted { start, thickness },
                DecorationKind::DashedUnderline => Paint::Dashed { start },
                DecorationKind::CurlyUnderline => {
                    // One quad per cell: each may lie over another background.
                    for column in decoration.columns.clone() {
                        let cell = column..column.saturating_add(1);
                        let cell = layout::cells(ink.surface, row, &cell, metrics);
                        let area = cell.intersect(line).intersect(ink.clip);
                        if area.is_empty() {
                            continue;
                        }
                        let paint = Paint::Curly {
                            start,
                            thickness,
                            height: line.bottom.abs_diff(line.top),
                            under: ink.under(self.scene, row, column),
                        };
                        self.push(Draw::Cells, &Quad { area, color, paint });
                    }
                    continue;
                }
            };
            let area = line.intersect(ink.clip);
            if !area.is_empty() {
                self.push(Draw::Cells, &Quad { area, color, paint });
            }
        }
    }

    fn cursor(&mut self, index: usize, shown: &'a ShownSurface, cursor: &Cursor, clip: Area) {
        let surface = &self.scene.surfaces[index];
        let metrics = &self.scene.metrics;
        let row = usize::from(cursor.row);
        let cells = layout::cells(surface, row, &cursor.columns, metrics);
        let thickness = metrics.box_thickness.max(1);
        let left = Area {
            right: cells.left.saturating_add_unsigned(thickness),
            ..cells
        };
        match cursor.shape {
            CursorShape::Block { text } => {
                self.fill(cells, clip, cursor.color);
                let below = blend::background(self.scene, index, row, cursor.columns.start);
                let ink = Ink {
                    index,
                    surface,
                    row_areas: &shown.rows,
                    clip: cells.intersect(clip),
                    layered: false,
                    recolor: Some(Recolor {
                        text: blend::apply_backdrops(self.scene, Some(index), text),
                        under: blend::over(below, cursor.color),
                    }),
                };
                for part in [
                    Part::Underlines,
                    Part::Glyphs,
                    Part::Strikethroughs,
                    Part::Primitives,
                ] {
                    self.part(&ink, part);
                }
            }
            CursorShape::Bar => self.fill(left, clip, cursor.color),
            CursorShape::Underline => {
                let top = metrics
                    .underline_position
                    .min(metrics.cell.height.saturating_sub(thickness));
                let top = cells.top.saturating_add_unsigned(top);
                let line = Area {
                    top,
                    bottom: top.saturating_add_unsigned(thickness),
                    ..cells
                };
                self.fill(line, clip, cursor.color);
            }
            CursorShape::Hollow => {
                // Edges that do not share corners, for translucent colors.
                let inner_top = cells
                    .top
                    .saturating_add_unsigned(thickness)
                    .min(cells.bottom);
                let inner_bottom = (cells.bottom.saturating_sub_unsigned(thickness)).max(inner_top);
                let inner_left = left.right.min(cells.right);
                let inner_right = (cells.right.saturating_sub_unsigned(thickness)).max(inner_left);
                let sides = Area {
                    top: inner_top,
                    bottom: inner_bottom,
                    ..cells
                };
                for edge in [
                    Area {
                        bottom: inner_top,
                        ..cells
                    },
                    Area {
                        top: inner_bottom,
                        ..cells
                    },
                    Area {
                        right: inner_left,
                        ..sides
                    },
                    Area {
                        left: inner_right,
                        ..sides
                    },
                ] {
                    self.fill(edge, clip, cursor.color);
                }
            }
        }
    }

    fn fill(&mut self, area: Area, clip: Area, color: Rgba) {
        let area = area.intersect(clip);
        if !area.is_empty() && color.0[3] > 0 {
            let paint = Paint::Fill;
            self.push(Draw::Cells, &Quad { area, color, paint });
        }
    }

    fn replace(&mut self, area: Area, clip: Area, color: Rgba) {
        let area = area.intersect(clip);
        if !area.is_empty() {
            let paint = Paint::Fill;
            self.push(Draw::Replace, &Quad { area, color, paint });
        }
    }

    fn push(&mut self, draw: Draw, quad: &Quad) {
        let index = self.batch.quads.len() as u64 / STRIDE;
        quad.encode(&mut self.batch.quads);
        self.extend(draw, index);
    }

    /// Draws the quad at `index` of the buffer `draw` reads, after what the pass draws so far.
    fn extend(&mut self, draw: Draw, index: u64) {
        let index = u32::try_from(index).unwrap_or(u32::MAX);
        let next: Range<u32> = index..index.saturating_add(1);
        match self.pass.draws.last_mut() {
            Some((last, range)) if *last == draw => range.end = next.end,
            _ => self.pass.draws.push((draw, next)),
        }
    }

    fn switch(&mut self, pass: Pass) {
        let previous = std::mem::replace(&mut self.pass, pass);
        if previous.into == Into::Layer && self.scene.background.0[3] < u8::MAX {
            // Atlas eviction can flush a layer mid-draw. Submit its replacement mask
            // with the same quads and clear it only when the layer itself starts.
            let mut coverage = new_pass(Into::Coverage, previous.clear);
            coverage.draws.extend(
                previous
                    .draws
                    .iter()
                    .filter_map(|(draw, range)| match draw {
                        Draw::LayerBackground => Some((Draw::Cells, range.clone())),
                        Draw::ReplaceFillLayer(_) => Some((Draw::FillCoverage, range.clone())),
                        _ => None,
                    }),
            );
            if coverage.clear || !coverage.draws.is_empty() {
                self.batch.passes.push(coverage);
            }
        }
        self.batch.passes.push(previous);
    }

    /// Draws what is batched and goes on in the same place.
    fn flush(&mut self) {
        let same = new_pass(self.pass.into, false);
        self.switch(same);
        self.gpu.submit(self.buffers, self.target_id, &self.batch);
        self.batch.quads.clear();
        self.batch.images.clear();
        self.batch.passes.clear();
    }
}
