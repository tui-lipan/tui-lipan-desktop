//! Turns the damaged part of a scene into quads, in paint order.
//!
//! Within a surface: backgrounds, images below text, underlines, glyphs, strikethroughs, images
//! above text, each for all rows, since ink reaches into neighboring rows; then the cursor. Every
//! quad is clipped to the damage, so a partial redraw paints exactly the pixels a full one would.

use std::ops::Range;

use tui_lipan_desktop_text::{Fonts, PixelOffset};

use crate::{
    area::Area,
    blend,
    damage::{Region, ShownSurface},
    gpu::{Batch, Draw, Gpu, Into, Pass},
    layout,
    quads::{IMAGE_STRIDE, ImageQuad, Paint, Quad, STRIDE},
    recolors,
    scene::{
        Cursor, CursorShape, Decoration, DecorationKind, Glyph, ImagePlane, Rgba, Row, Scene,
        Surface,
    },
};

pub(crate) fn paint(
    gpu: &mut Gpu,
    fonts: &mut Fonts,
    scene: &Scene,
    shown: &[ShownSurface],
    region: &Region,
) {
    let mut painter = Painter {
        gpu,
        fonts,
        scene,
        areas: region.areas(),
        batch: Batch::default(),
        pass: new_pass(Into::Target, false),
    };
    for area in painter.areas {
        let Rgba([red, green, blue, _]) = blend::apply_backdrops(scene, None, scene.background);
        painter.fill(*area, *area, Rgba([red, green, blue, u8::MAX]));
    }
    for (index, shown) in shown.iter().enumerate() {
        painter.surface(index, shown);
    }
    painter.flush();
    if scene.surfaces.iter().all(|s| !needs_layer(s)) {
        gpu.drop_layer();
    }
}

/// Parts of a row, in paint order.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Backgrounds,
    Images(ImagePlane),
    Underlines,
    Glyphs,
    Strikethroughs,
}

/// The rows of a surface that reach into an area.
struct Ink<'a> {
    index: usize,
    surface: &'a Surface,
    row_areas: &'a [Area],
    clip: Area,
    /// Replaces every color, for text inside a block cursor.
    recolor: Option<Recolor>,
}

#[derive(Clone, Copy)]
struct Recolor {
    text: Rgba,
    under: Rgba,
}

impl<'a> Ink<'a> {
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

    fn color(&self, color: Rgba) -> Rgba {
        self.recolor.map_or(color, |recolor| recolor.text)
    }
}

fn needs_layer(surface: &Surface) -> bool {
    let opacity = layout::opacity(surface);
    opacity > 0.0 && opacity < 1.0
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
    fonts: &'a mut Fonts,
    scene: &'a Scene,
    areas: &'a [Area],
    /// Encoded, for the passes of this batch.
    batch: Batch,
    pass: Pass,
}

impl<'a> Painter<'a> {
    fn surface(&mut self, index: usize, shown: &'a ShownSurface) {
        let surface = &self.scene.surfaces[index];
        let opacity = layout::opacity(surface);
        let bounds = Area::from(surface.clip);
        if opacity == 0.0 || !self.areas.iter().any(|area| area.intersects(bounds)) {
            return;
        }
        let layered = needs_layer(surface);
        if layered {
            self.switch(new_pass(Into::Layer, true));
        }
        let areas = self.areas;
        for part in [
            Part::Backgrounds,
            Part::Images(ImagePlane::BelowText),
            Part::Underlines,
            Part::Glyphs,
            Part::Strikethroughs,
            Part::Images(ImagePlane::AboveText),
        ] {
            for area in areas {
                let ink = Ink {
                    index,
                    surface,
                    row_areas: &shown.rows,
                    clip: area.intersect(bounds),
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
            self.switch(new_pass(Into::Target, false));
            for area in areas {
                let area = area.intersect(bounds);
                if !area.is_empty() {
                    let quad = Quad {
                        area,
                        color: Rgba([0; 4]),
                        paint: Paint::Layer { opacity },
                    };
                    self.push(Draw::Composite, &quad);
                }
            }
        }
    }

    fn part(&mut self, ink: &Ink<'a>, part: Part) {
        if let Part::Images(plane) = part {
            self.images(ink, plane);
            return;
        }
        for (index, row) in ink.rows() {
            match part {
                Part::Backgrounds => {
                    for run in &row.backgrounds {
                        let metrics = &self.scene.metrics;
                        let area = layout::cells(ink.surface, index, &run.columns, metrics);
                        let color = blend::apply_backdrops(self.scene, Some(ink.index), run.color);
                        self.fill(area, ink.clip, color);
                    }
                }
                Part::Underlines | Part::Strikethroughs => {
                    let over = part == Part::Strikethroughs;
                    for decoration in &row.decorations {
                        if over == (decoration.kind == DecorationKind::Strikethrough) {
                            self.decoration(ink, index, decoration);
                        }
                    }
                }
                Part::Glyphs => {
                    for glyph in &row.glyphs {
                        self.glyph(ink, index, glyph);
                    }
                }
                Part::Images(_) => {}
            }
        }
    }

    fn images(&mut self, ink: &Ink<'_>, plane: ImagePlane) {
        let origin = layout::origin(ink.surface);
        let placed = ink.surface.images.iter();
        for placement in placed.filter(|placement| placement.plane == plane) {
            let Some(texture) = self.gpu.textures.get(placement.image) else {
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
                let Some(recolor) = self.gpu.recolors.get(recolored.recolor) else {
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
            quads.extend(plain.into_iter().map(|area| (area, recolors::NONE)));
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

    fn glyph(&mut self, ink: &Ink<'_>, row: usize, glyph: &Glyph) {
        let key = glyph.placed.key;
        let Some(extent) = self.gpu.glyphs.extent(self.fonts, key) else {
            return;
        };
        let area = layout::glyph(ink.surface, row, glyph, extent, &self.scene.metrics);
        if !area.intersects(ink.clip) {
            return;
        }
        let at = PixelOffset {
            x: area.left,
            y: area.top,
        };
        let mut sprite = self.gpu.glyphs.sprite(self.fonts, key, at);
        if sprite.is_err() {
            // What is batched uses every stored glyph. Draw it, so they may be evicted.
            self.flush();
            self.gpu.glyphs.begin();
            sprite = self.gpu.glyphs.sprite(self.fonts, key, at);
        }
        if let Ok(Some(sprite)) = sprite {
            let quad = Quad {
                area: area.intersect(ink.clip),
                color: ink.color(glyph.color),
                paint: Paint::Glyph {
                    sprite,
                    under: ink.under(self.scene, row, glyph.placed.column),
                },
            };
            self.push(Draw::Cells, &quad);
        }
    }

    fn decoration(&mut self, ink: &Ink<'_>, row: usize, decoration: &Decoration) {
        let metrics = &self.scene.metrics;
        let color = ink.color(decoration.color);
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
                    recolor: Some(Recolor {
                        text: blend::apply_backdrops(self.scene, Some(index), text),
                        under: blend::over(below, cursor.color),
                    }),
                };
                for part in [Part::Underlines, Part::Glyphs, Part::Strikethroughs] {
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
        self.batch
            .passes
            .push(std::mem::replace(&mut self.pass, pass));
    }

    /// Draws what is batched and goes on in the same place.
    fn flush(&mut self) {
        let same = new_pass(self.pass.into, false);
        self.switch(same);
        self.gpu.submit(&self.batch);
        self.batch.quads.clear();
        self.batch.images.clear();
        self.batch.passes.clear();
    }
}
