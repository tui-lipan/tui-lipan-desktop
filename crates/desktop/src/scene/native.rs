//! Translate surface-local drawing commands and retain the inverse mapping for pointer input.
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

use std::ops::Range;

use tui_lipan::host::{
    HostEvent, NativeAlign, NativeFont, NativePrimitive, NativeRect, NativeSpan,
};
use tui_lipan::style::Color;
use tui_lipan_desktop_render::{Glyph, PixelPoint, Primitive, PrimitiveInk, Rgba, Row};
use tui_lipan_desktop_text::{
    FaceStyle, Fonts, LineGlyph, LineSpan, PixelOffset, PixelRect, PixelSize, PlacedGlyph,
};
use unicode_width::UnicodeWidthStr;

use super::{FrameScene, Palette, Translucency, with_alpha};

// Scaling a cell-aligned edge and then intersecting clips may move it a few
// floating-point steps across the boundary. Preserve intentional subpixel edges.
fn snap(value: f32) -> f32 {
    let nearest = value.round();
    if (value - nearest).abs() <= 4.0 * f32::EPSILON * value.abs().max(1.0) {
        nearest
    } else {
        value
    }
}

fn pixels(rect: NativeRect) -> PixelRect {
    let x = snap(rect.x).floor();
    let y = snap(rect.y).floor();
    PixelRect {
        origin: PixelOffset {
            x: x as i32,
            y: y as i32,
        },
        size: PixelSize {
            width: (snap(rect.x + rect.width).ceil() - x) as u32,
            height: (snap(rect.y + rect.height).ceil() - y) as u32,
        },
    }
}

/// Keep fallback backgrounds. Suppress grid glyphs only where the host requests replacement.
fn mask(commands: &[NativePrimitive], rows: &mut [Row], cell: PixelSize) {
    for command in commands {
        let (NativePrimitive::Box {
            replace: Some(replace),
            clip,
            ..
        }
        | NativePrimitive::Text {
            replace: Some(replace),
            clip,
            ..
        }) = command
        else {
            continue;
        };
        let area = replace.intersection(*clip);
        if area.width <= 0.0 || area.height <= 0.0 {
            continue;
        }
        let start = snap(area.y / cell.height as f32).floor() as usize;
        let end = snap((area.y + area.height) / cell.height as f32).ceil() as usize;
        let first = snap(area.x / cell.width as f32).floor() as u16;
        let after = snap((area.x + area.width) / cell.width as f32).ceil() as u16;
        for row in rows.iter_mut().take(end).skip(start) {
            row.glyphs
                .retain(|glyph| !(first..after).contains(&glyph.placed.column));
        }
    }
}

struct RunColors {
    ink: Rgba,
    background: Option<Rgba>,
}

fn surface_fill(rgb: [u8; 3], translucency: &mut Translucency) -> Rgba {
    Rgba(with_alpha(rgb, translucency.alpha(rgb)))
}

fn runs<'a>(
    text: &'a str,
    base: NativeSpan,
    spans: &[NativeSpan],
    palette: &Palette,
    translucency: &mut Translucency,
    backdrop: Option<Rgba>,
) -> (Vec<LineSpan<'a>>, Vec<RunColors>) {
    let mut runs = Vec::with_capacity(spans.len() + 1);
    let mut colors = Vec::with_capacity(spans.len() + 1);
    let mut current = base;
    for next in spans.iter().copied().chain([NativeSpan {
        start: text.len() as u32,
        ..base
    }]) {
        let Some(part) = text.get(current.start as usize..next.start as usize) else {
            continue;
        };
        if !part.is_empty() {
            let style = match (current.bold, current.italic) {
                (true, true) => FaceStyle::BoldItalic,
                (false, true) => FaceStyle::Italic,
                (true, false) => FaceStyle::Bold,
                (false, false) => FaceStyle::Regular,
            };
            runs.push(LineSpan {
                text: part,
                style,
                monospace: current.font == NativeFont::Mono,
            });
            let rgb = palette.resolve(
                current.color,
                palette.foreground,
                current.bold && palette.bold_is_bright,
            );
            let alpha = if current.color == Color::Transparent {
                0
            } else {
                255
            };
            let background = backdrop.map(|base| {
                let [r, g, b, _] = base.0;
                current
                    .background
                    .filter(|&bg| bg != Color::Transparent)
                    .map_or(base, |color| {
                        surface_fill(palette.resolve(color, [r, g, b], false), translucency)
                    })
            });
            colors.push(RunColors {
                ink: Rgba(with_alpha(rgb, alpha)),
                background,
            });
        }
        current = next;
    }
    (runs, colors)
}

fn push_box(
    output: &mut Vec<Primitive>,
    palette: &Palette,
    background: [u8; 3],
    translucency: &mut Translucency,
    command: &NativePrimitive,
) {
    let NativePrimitive::Box {
        rect,
        clip,
        fill,
        stroke,
        radius,
        ..
    } = command
    else {
        return;
    };
    let area = rect.intersection(*clip);
    if area.width <= 0.0 || area.height <= 0.0 {
        return;
    }
    let mut draw = |color: Color, stroke: f32| {
        if color != Color::Transparent {
            let rgb = palette.resolve(color, background, false);
            let color = if stroke > 0.0 {
                Rgba(with_alpha(rgb, 255))
            } else {
                surface_fill(rgb, translucency)
            };
            output.push(Primitive {
                clip: pixels(area),
                ink: PrimitiveInk::Box {
                    origin: PixelPoint {
                        x: rect.x,
                        y: rect.y,
                    },
                    width: rect.width,
                    height: rect.height,
                    radius: *radius,
                    stroke,
                    color,
                },
            });
        }
    };
    draw(*fill, 0.0);
    if let Some((color, width)) = stroke
        && *width > 0.0
    {
        draw(*color, *width);
    }
}

fn fill(output: &mut Vec<Primitive>, area: NativeRect, color: Rgba) {
    if area.width > 0.0 && area.height > 0.0 {
        output.push(Primitive {
            clip: pixels(area),
            ink: PrimitiveInk::Box {
                origin: PixelPoint {
                    x: area.x,
                    y: area.y,
                },
                width: area.width,
                height: area.height,
                radius: 0.0,
                stroke: 0.0,
                color,
            },
        });
    }
}

struct LinePlacement {
    cell: PixelSize,
    area: NativeRect,
    rect: NativeRect,
    x: f32,
}

impl LinePlacement {
    fn draw(
        &self,
        output: &mut Vec<Primitive>,
        glyphs: &[LineGlyph],
        colors: &[RunColors],
        backdrop: Option<Rgba>,
    ) {
        let Self {
            cell,
            area,
            rect,
            x,
        } = *self;
        let groups =
            || glyphs.chunk_by(|a, b| colors[a.span].background == colors[b.span].background);
        // Paint every highlight before any glyph, including italic overhangs.
        if let Some(base) = backdrop {
            for group in groups() {
                let Some(bg) = colors[group[0].span].background.filter(|&bg| bg != base) else {
                    continue;
                };
                for run in group.chunk_by(|a, b| {
                    (a.advance.end - b.advance.start).abs() < 0.01
                        || (b.advance.end - a.advance.start).abs() < 0.01
                }) {
                    let left = run
                        .iter()
                        .map(|g| g.advance.start)
                        .fold(f32::INFINITY, f32::min);
                    let right = run
                        .iter()
                        .map(|g| g.advance.end)
                        .fold(f32::NEG_INFINITY, f32::max);
                    let left = (x + left).round();
                    let right = (x + right).round();
                    let highlight = NativeRect::new(left, rect.y, right - left, rect.height);
                    fill(output, area.intersection(highlight), bg);
                }
            }
        }
        // Coverage correction samples the background of each glyph's first cell.
        let row = ((rect.y + rect.height * 0.5) / cell.height as f32) as u16;
        let top = f32::from(row) * cell.height as f32;
        for group in groups() {
            let background = colors[group[0].span].background;
            let glyphs = group
                .iter()
                .map(|glyph| {
                    let column = snap((x + glyph.advance.start) / cell.width as f32) as u16;
                    let left = f32::from(column) * cell.width as f32;
                    let placed = PlacedGlyph {
                        key: glyph.key,
                        column,
                        offset: PixelOffset {
                            x: ((x + glyph.x).round() - left) as i32,
                            y: ((rect.y + glyph.y).round() - top) as i32,
                        },
                    };
                    Glyph {
                        placed,
                        color: colors[glyph.span].ink,
                    }
                })
                .collect();
            output.push(Primitive {
                clip: pixels(area),
                ink: PrimitiveInk::Text {
                    row,
                    glyphs,
                    background,
                },
            });
        }
    }
}

fn convert(
    fonts: &mut Fonts,
    palette: &Palette,
    background: [u8; 3],
    translucency: &mut Translucency,
    commands: &[NativePrimitive],
    rows: &mut [Row],
) -> (Vec<Primitive>, Vec<LineHit>) {
    let mut output = Vec::with_capacity(commands.len());
    let mut hits = Vec::new();
    let cell = fonts.metrics().cell;
    mask(commands, rows, cell);
    for command in commands {
        match command {
            NativePrimitive::Box { .. } => {
                push_box(&mut output, palette, background, translucency, command);
            }
            NativePrimitive::Text {
                rect,
                clip,
                text,
                color,
                font,
                size,
                bold,
                italic,
                align,
                spans,
                backdrop,
                replace,
            } => {
                let area = rect.intersection(*clip);
                if area.width <= 0.0 || area.height <= 0.0 {
                    continue;
                }
                let base = NativeSpan {
                    start: 0,
                    color: *color,
                    background: None,
                    font: *font,
                    bold: *bold,
                    italic: *italic,
                };
                let backdrop = backdrop
                    .filter(|&color| color != Color::Transparent)
                    .map(|color| {
                        surface_fill(palette.resolve(color, background, false), translucency)
                    });
                if let (Some(source), Some(bg)) = (replace, backdrop) {
                    fill(&mut output, source.intersection(*clip), bg);
                }
                let (parts, colors) = runs(text, base, spans, palette, translucency, backdrop);
                let line = fonts.shape_line(&parts, *size, rect.width, rect.height);
                let x = rect.x
                    + (rect.width - line.width).max(0.0)
                        * match align {
                            NativeAlign::Left => 0.0,
                            NativeAlign::Center => 0.5,
                            NativeAlign::Right => 1.0,
                        };
                let placement = LinePlacement {
                    cell,
                    area,
                    rect: *rect,
                    x,
                };
                placement.draw(&mut output, &line.glyphs, &colors, backdrop);
                if let Some(source) = replace {
                    let clusters: Vec<_> = line
                        .glyphs
                        .into_iter()
                        .filter(|glyph| !glyph.advance.is_empty())
                        .map(|glyph| Cluster {
                            x: x + glyph.advance.start..x + glyph.advance.end,
                            bytes: glyph.cluster,
                            rtl: glyph.rtl,
                        })
                        .collect();
                    if !clusters.is_empty() {
                        hits.push(LineHit {
                            area,
                            source: *source,
                            clusters,
                            text: text.clone(),
                        });
                    }
                }
            }
        }
    }
    (output, hits)
}

pub(super) struct LineHit {
    area: NativeRect,
    source: NativeRect,
    clusters: Vec<Cluster>,
    text: String,
}

struct Cluster {
    x: Range<f32>,
    bytes: Range<usize>,
    rtl: bool,
}

impl LineHit {
    fn target(&self, x: f32, y: f32, cell: PixelSize) -> Option<(f32, f32)> {
        let r = self.area;
        if !(r.x..r.x + r.width).contains(&x) || !(r.y..r.y + r.height).contains(&y) {
            return None;
        }
        // Leading and trailing space still belong to the allocated line. Pick by
        // visual distance so the same rule works for mixed-direction runs.
        let distance = |c: &Cluster| (x - c.x.end).max(c.x.start - x);
        let cluster = self
            .clusters
            .iter()
            .find(|c| c.x.contains(&x))
            .or_else(|| {
                self.clusters
                    .iter()
                    .min_by(|a, b| distance(a).total_cmp(&distance(b)))
            })?;
        let fraction = ((x - cluster.x.start) / (cluster.x.end - cluster.x.start)).clamp(0.0, 1.0);
        let fraction = if cluster.rtl {
            1.0 - fraction
        } else {
            fraction
        };
        let col = self.text.get(..cluster.bytes.start)?.width() as f32;
        let width = self.text.get(cluster.bytes.clone())?.width() as f32 * cell.width as f32;
        let dx = col * cell.width as f32 + (fraction * width).min((width - 1.0).max(0.0));
        let dy = (y - r.y) / r.height * self.source.height;
        Some((
            self.source.x + dx.min((self.source.width - 1.0).max(0.0)),
            self.source.y + dy,
        ))
    }
}

impl FrameScene {
    pub(super) fn update_primitives(
        &mut self,
        fonts: &mut Fonts,
        commands: &[NativePrimitive],
        frame_bg: [u8; 3],
        translucency: &mut Translucency,
        surface: &mut super::RenderSurface,
    ) {
        match &surface.damage {
            super::RenderDamage::Full => {
                let (primitives, hits) = convert(
                    fonts,
                    &self.palette,
                    frame_bg,
                    translucency,
                    commands,
                    &mut surface.rows,
                );
                surface.primitives = primitives;
                if hits.is_empty() {
                    self.hits.remove(&surface.id);
                } else {
                    self.hits.insert(surface.id, hits);
                }
            }
            super::RenderDamage::Rows(_) => {
                // A changed display list always produces full damage. Partial updates
                // only need to mask any fallback glyphs written into the grid again.
                mask(commands, &mut surface.rows, fonts.metrics().cell);
            }
            super::RenderDamage::None => {}
        }
    }

    /// Translate a pointer in content pixels through the topmost visible line to grid coordinates.
    pub(crate) fn remap_pointer(&self, mut event: HostEvent) -> HostEvent {
        let HostEvent::Pointer(pointer) = &mut event else {
            return event;
        };
        if pointer.outside || self.hits.is_empty() {
            return event;
        }
        let Some(scene) = self.scene() else {
            return event;
        };
        let cell = scene.metrics.cell;
        let (sx, sy) = pointer.sub_cell.unwrap_or_default();
        let px = f32::from(pointer.column) * cell.width as f32
            + f32::from(sx)
            + self.content_origin.x as f32;
        let py = f32::from(pointer.row) * cell.height as f32
            + f32::from(sy)
            + self.content_origin.y as f32;
        for surface in scene.surfaces.iter().rev() {
            let clip = surface.clip;
            let x = px - surface.origin.x;
            let y = py - surface.origin.y;
            if surface.opacity <= 0.0
                || !(0.0..clip.size.width as f32).contains(&(px - clip.origin.x as f32))
                || !(0.0..clip.size.height as f32).contains(&(py - clip.origin.y as f32))
            {
                continue;
            }
            if let Some((tx, ty)) = self
                .hits
                .get(&surface.id)
                .and_then(|lines| lines.iter().rev().find_map(|line| line.target(x, y, cell)))
            {
                let tx = (surface.origin.x + tx - self.content_origin.x as f32) as u32;
                let ty = (surface.origin.y + ty - self.content_origin.y as f32) as u32;
                pointer.column = (tx / cell.width) as u16;
                pointer.row = (ty / cell.height) as u16;
                pointer.sub_cell = Some(((tx % cell.width) as u16, (ty % cell.height) as u16));
                break;
            }
            // An opaque grid cell in a floating surface hides text behind it.
            if x >= 0.0
                && y >= 0.0
                && surface
                    .rows
                    .get((y / cell.height as f32) as usize)
                    .is_some_and(|row| {
                        row.backgrounds
                            .iter()
                            .any(|bg| bg.columns.contains(&((x / cell.width as f32) as u16)))
                    })
            {
                break;
            }
        }
        event
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::test_fonts;
    use super::*;
    use tui_lipan_desktop_text::ShapeCell;

    #[test]
    fn zoomed_replacement_leaves_adjacent_rows_and_columns_intact() {
        let mut fonts = test_fonts();
        let cells = [2, 3, 4].map(|column| ShapeCell {
            column,
            width: 1,
            grapheme: "x",
            style: FaceStyle::Regular,
        });
        let mut placed = Vec::new();
        fonts.shape(&cells, &mut placed);
        let mut rows = vec![
            Row {
                glyphs: placed
                    .into_iter()
                    .map(|placed| Glyph {
                        placed,
                        color: Rgba([255; 4])
                    })
                    .collect(),
                ..Row::default()
            };
            5
        ];
        let scale = 21.0_f32 / 20.0;
        let rect = NativeRect::new(60.0 * scale, 60.0 * scale, 21.0, 21.0);
        mask(
            &[NativePrimitive::Box {
                rect,
                clip: rect,
                replace: Some(rect),
                fill: Color::White,
                stroke: None,
                radius: 0.0,
            }],
            &mut rows,
            PixelSize {
                width: 21,
                height: 21,
            },
        );
        assert_eq!(rows[2].glyphs.len(), 3);
        assert_eq!(
            rows[3]
                .glyphs
                .iter()
                .map(|g| g.placed.column)
                .collect::<Vec<_>>(),
            [2, 4]
        );
        assert_eq!(rows[4].glyphs.len(), 3);
    }

    #[test]
    fn highlight_tracks_shaped_advances_and_clears_the_old_grid_highlight() {
        let mut fonts = test_fonts();
        let span = |start, bg| NativeSpan {
            start,
            color: Color::White,
            background: Some(bg),
            bold: false,
            italic: false,
            font: NativeFont::Mono,
        };
        let rect = NativeRect::new(0.0, 0.0, 60.0, 20.0);
        let text = NativePrimitive::Text {
            rect,
            clip: NativeRect::new(0.0, 0.0, 55.0, 20.0),
            replace: Some(rect),
            text: "MMM".to_owned(),
            font: NativeFont::Mono,
            size: 10.0,
            color: Color::White,
            bold: false,
            italic: false,
            align: NativeAlign::Left,
            backdrop: Some(Color::Black),
            spans: vec![
                span(0, Color::Black),
                span(1, Color::Rgb(7, 8, 9)),
                span(2, Color::Black),
            ],
        };
        let mut translucency =
            Translucency::new(crate::TranslucentCells::WindowBackground, [0; 3], 90);
        let (commands, _) = convert(
            &mut fonts,
            &Palette::default(),
            [0; 3],
            &mut translucency,
            &[text],
            &mut [],
        );
        assert_eq!(commands[0].clip.size.width, 55);
        assert!(matches!(
            commands[0].ink,
            PrimitiveInk::Box {
                color: Rgba([0, 0, 0, 90]),
                ..
            }
        ));
        assert_eq!(commands[1].clip.origin.x, 6);
        assert_eq!(commands[1].clip.size.width, 6);
        assert!(matches!(
            commands[1].ink,
            PrimitiveInk::Box {
                color: Rgba([7, 8, 9, 255]),
                ..
            }
        ));
        assert!(matches!(
            commands[3].ink,
            PrimitiveInk::Text {
                background: Some(Rgba([7, 8, 9, 255])),
                ..
            }
        ));
    }

    #[test]
    fn drag_across_alignment_space_stays_on_the_visual_edge_cluster() {
        let cell = PixelSize {
            width: 10,
            height: 20,
        };
        let mut line = LineHit {
            area: NativeRect::new(0.0, 0.0, 200.0, 20.0),
            source: NativeRect::new(0.0, 0.0, 200.0, 20.0),
            text: "abcdefghijklmnopqrst".to_owned(),
            clusters: vec![
                Cluster {
                    x: 10.0..15.0,
                    bytes: 0..1,
                    rtl: false,
                },
                Cluster {
                    x: 105.0..110.0,
                    bytes: 19..20,
                    rtl: false,
                },
            ],
        };
        let target = |line: &LineHit, x| line.target(x, 4.0, cell).map(|p| p.0 as u32);
        assert_eq!(target(&line, 109.0), Some(198));
        assert_eq!(target(&line, 110.0), Some(199));
        assert_eq!(target(&line, 190.0), Some(199));
        assert_eq!(target(&line, 200.0), None);
        line.clusters = vec![
            Cluster {
                x: 105.0..110.0,
                bytes: 0..1,
                rtl: true,
            },
            Cluster {
                x: 10.0..15.0,
                bytes: 19..20,
                rtl: true,
            },
        ];
        assert_eq!(target(&line, 1.0), Some(199));
        assert_eq!(target(&line, 190.0), Some(0));
    }
}
