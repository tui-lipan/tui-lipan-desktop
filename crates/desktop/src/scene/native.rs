//! Translate surface-local drawing commands and retain the inverse mapping for pointer input.
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

use std::ops::Range;

use tui_lipan::host::{
    HostEvent, NativeAlign, NativeCluster, NativeFont, NativeHitMap, NativeParagraph,
    NativePrimitive, NativeRect, NativeSpan,
};
use tui_lipan::style::Color;
use tui_lipan_desktop_render::{
    Glyph, Label, Outline, PixelPoint, Primitive, PrimitiveInk, Rgba, Row,
};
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

/// Clear only the requested cells. A label keeps the glyphs until they are
/// transferred into the display list, even when its background is masked.
fn mask(commands: &[NativePrimitive], rows: &mut [Row], cell: PixelSize) {
    for command in commands {
        let (area, erase_background, erase_glyphs) = match command {
            NativePrimitive::Box {
                replace: Some(rect),
                clip,
                ..
            }
            | NativePrimitive::Text {
                replace: Some(rect),
                clip,
                ..
            } => (rect.intersection(*clip), false, true),
            NativePrimitive::Mask { rect, clip, glyphs } => {
                (rect.intersection(*clip), true, *glyphs)
            }
            _ => continue,
        };
        if area.width <= 0.0 || area.height <= 0.0 {
            continue;
        }
        let start = snap(area.y / cell.height as f32).floor() as usize;
        let end = snap((area.y + area.height) / cell.height as f32).ceil() as usize;
        let first = snap(area.x / cell.width as f32).floor() as u16;
        let after = snap((area.x + area.width) / cell.width as f32).ceil() as u16;
        for row in rows.iter_mut().take(end).skip(start) {
            if erase_background {
                // Runs are ordered and disjoint. Only one can straddle both ends.
                let mut tail = None;
                row.backgrounds.retain_mut(|run| {
                    if run.glass.is_some() || run.columns.end <= first || run.columns.start >= after
                    {
                        return true;
                    }
                    if run.columns.start < first {
                        if run.columns.end > after {
                            let mut right = run.clone();
                            right.columns.start = after;
                            tail = Some(right);
                        }
                        run.columns.end = first;
                    } else {
                        run.columns.start = after;
                    }
                    !run.columns.is_empty()
                });
                if let Some(run) = tail {
                    let i = row.backgrounds.partition_point(|r| r.columns.start < after);
                    row.backgrounds.insert(i, run);
                }
            }
            if erase_glyphs {
                row.glyphs
                    .retain(|glyph| !(first..after).contains(&glyph.placed.column));
            }
        }
    }
}

fn lift_label(rows: &mut [Row], cell: PixelSize, rect: NativeRect, offset: f32, label: &mut Label) {
    let Some(row) = rows.get_mut(usize::from(label.row)) else {
        return;
    };
    let first = snap(rect.x / cell.width as f32).round() as u16;
    let after = snap((rect.x + rect.width) / cell.width as f32).round() as u16;
    // Alignment changes are always whole cells. Move all three planes
    // together, including reversed badges and underlines on hovered links.
    let shift = (offset / cell.width as f32).round() as i16;
    let relocated = |columns: &Range<u16>| {
        let start = columns.start.max(first);
        let end = columns.end.min(after);
        (start < end).then(|| start.saturating_add_signed(shift)..end.saturating_add_signed(shift))
    };
    let content = &mut label.content;
    content.backgrounds.clear();
    for bg in &row.backgrounds {
        if bg.glass.is_none()
            && bg.color.0[..3] != label.background.0[..3]
            && let Some(columns) = relocated(&bg.columns)
        {
            let mut run = bg.clone();
            run.columns = columns;
            content.backgrounds.push(run);
        }
    }
    content.decorations.clear();
    row.decorations.retain_mut(|line| {
        let Some(columns) = relocated(&line.columns) else {
            return true;
        };
        let mut lifted = line.clone();
        lifted.columns = columns;
        content.decorations.push(lifted);
        if line.columns.start < first {
            line.columns.end = first;
        } else {
            line.columns.start = after;
        }
        !line.columns.is_empty()
    });
    content.glyphs.clear();
    row.glyphs.retain(|glyph| {
        if !(first..after).contains(&glyph.placed.column) {
            return true;
        }
        let mut lifted = glyph.clone();
        lifted.placed.column = lifted.placed.column.saturating_add_signed(shift);
        content.glyphs.push(lifted);
        false
    });
}

struct RunColors {
    end: usize,
    ink: Rgba,
    background: Option<Rgba>,
}

fn surface_fill(rgb: [u8; 3], translucency: &mut Translucency) -> Rgba {
    Rgba(with_alpha(rgb, translucency.alpha(rgb)))
}

fn line_span(text: &str, span: NativeSpan) -> LineSpan<'_> {
    let style = match (span.bold, span.italic) {
        (true, true) => FaceStyle::BoldItalic,
        (false, true) => FaceStyle::Italic,
        (true, false) => FaceStyle::Bold,
        (false, false) => FaceStyle::Regular,
    };
    LineSpan {
        text,
        style,
        monospace: span.font == NativeFont::Mono,
    }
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
            runs.push(line_span(part, current));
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
                end: next.start as usize,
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
    glass: Option<(NativeRect, Color)>,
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
    // Glass already resolves the actual backdrop at each cell. Its flattened
    // fallback color would paint an opaque strip along the rounded edge.
    if glass != Some((*rect, *fill)) {
        draw(*fill, 0.0);
    }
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
        text: &str,
        glyphs: &mut [LineGlyph],
        colors: &[RunColors],
        backdrop: Option<Rgba>,
    ) {
        // The shaper can keep a ligature across a color-only boundary.
        // Paint it through adjacent clips using the same logical widths as
        // hit testing. Keep the original advance and glyph key throughout.
        let mut start = 0;
        if colors.len() > 1 {
            for i in 0..glyphs.len() {
                let g = &glyphs[i];
                if colors[g.span].end >= g.cluster.end || g.advance.is_empty() {
                    continue;
                }
                let width = text[g.cluster.clone()].width();
                if width == 0 {
                    continue;
                }
                self.paint(output, &glyphs[start..i], colors, backdrop);
                let g = &mut glyphs[i];
                let original = g.span;
                let edge = |byte: usize| {
                    let fraction = text[g.cluster.start..byte].width() as f32 / width as f32;
                    let fraction = if g.rtl { 1.0 - fraction } else { fraction };
                    (self.x + g.advance.start + fraction * (g.advance.end - g.advance.start))
                        .round()
                };
                let mut from = g.cluster.start;
                for (span, run) in colors.iter().enumerate().skip(original) {
                    let to = run.end.min(g.cluster.end);
                    let a = edge(from);
                    let b = edge(to);
                    let first = from == g.cluster.start;
                    let last = to == g.cluster.end;
                    let (leftmost, rightmost) = if g.rtl { (last, first) } else { (first, last) };
                    let left = if leftmost { self.area.x } else { a.min(b) };
                    let right = if rightmost {
                        self.area.x + self.area.width
                    } else {
                        a.max(b)
                    };
                    let area = self.area.intersection(NativeRect::new(
                        left,
                        self.rect.y,
                        right - left,
                        self.rect.height,
                    ));
                    if area.width > 0.0 {
                        g.span = span;
                        Self { area, ..*self }.paint(
                            output,
                            std::slice::from_ref(g),
                            colors,
                            backdrop,
                        );
                    }
                    if to == g.cluster.end {
                        break;
                    }
                    from = to;
                }
                g.span = original;
                start = i + 1;
            }
        }
        self.paint(output, &glyphs[start..], colors, backdrop);
    }

    fn paint(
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

fn chrome(
    command: &NativePrimitive,
    palette: &Palette,
    background: [u8; 3],
    cell: PixelSize,
    rows: &mut [Row],
    output: &mut Vec<Primitive>,
) {
    match command {
        NativePrimitive::Contour { .. } | NativePrimitive::Mask { .. } => {}
        NativePrimitive::Label {
            rect,
            clip,
            background: paper,
            footer,
            overlay,
            offset_x,
        } => {
            let mut label = Label {
                row: snap(rect.y / cell.height as f32).round() as u16,
                content: Row::default(),
                background: Rgba(with_alpha(palette.resolve(*paper, background, false), 255)),
                footer: *footer,
                overlay: *overlay,
                outline: Outline::None,
            };
            lift_label(rows, cell, *rect, *offset_x, &mut label);
            output.push(Primitive {
                clip: pixels(*clip),
                ink: PrimitiveInk::Label(label),
            });
        }
        NativePrimitive::Accent {
            rect,
            clip,
            fill: color,
            radius,
        } => {
            if *color != Color::Transparent {
                output.push(Primitive {
                    clip: pixels(rect.intersection(*clip)),
                    ink: PrimitiveInk::Accent {
                        origin: PixelPoint {
                            x: rect.x,
                            y: rect.y,
                        },
                        width: rect.width,
                        height: rect.height,
                        radius: *radius,
                        color: Rgba(with_alpha(palette.resolve(*color, background, false), 255)),
                    },
                });
            }
        }
        NativePrimitive::Box { .. } | NativePrimitive::Text { .. } => unreachable!(),
    }
}

struct Drawing {
    output: Vec<Primitive>,
    hits: Vec<LineHit>,
}

impl Drawing {
    // Replace a complete range or keep every original command. In particular a
    // missing font on the last line must not leave the first line drawn twice.
    fn paragraph(
        &mut self,
        paragraph: &NativeParagraph,
        fonts: &mut Fonts,
        palette: &Palette,
        background: [u8; 3],
        translucency: &mut Translucency,
    ) -> Option<()> {
        let cell = fonts.metrics().cell;
        let lines = paragraph.reflow_styled(|text, spans| {
            let parts: Vec<_> = spans
                .iter()
                .enumerate()
                .map(|(i, span)| {
                    let end = spans.get(i + 1).map_or(text.len(), |s| s.start as usize);
                    line_span(&text[span.start as usize..end], *span)
                })
                .collect();
            fonts
                .measure_line(&parts, paragraph.size, cell.height as f32)
                .unwrap_or_default()
        })?;
        let backdrop = paragraph
            .backdrop
            .map(|color| surface_fill(palette.resolve(color, background, false), translucency));
        let mut shaped = Vec::with_capacity(lines.len());
        for line in lines {
            let (parts, colors) = runs(
                line.text,
                paragraph.style,
                &line.spans,
                palette,
                translucency,
                backdrop,
            );
            let glyphs = fonts
                .shape_line(&parts, paragraph.size, line.rect.width, line.rect.height)
                .glyphs;
            if !glyphs.iter().any(|g| !g.advance.is_empty()) {
                return None;
            }
            shaped.push((line, glyphs, colors));
        }
        if let Some(bg) = backdrop {
            fill(
                &mut self.output,
                paragraph.rect.intersection(paragraph.clip),
                bg,
            );
        }
        let mut remaining = shaped.into_iter();
        while let Some((line, mut glyphs, colors)) = remaining.next() {
            let placement = LinePlacement {
                cell,
                area: line.clip,
                rect: line.rect,
                x: line.rect.x,
            };
            placement.draw(&mut self.output, line.text, &mut glyphs, &colors, backdrop);
            let clusters = clusters(glyphs, 0.0);
            // The rows vacated by a shorter paragraph still belong to its
            // allocation. A drag through them should end at its logical end.
            let bottom = line.rect.y + line.rect.height;
            let spare = paragraph.rect.y + paragraph.rect.height - bottom;
            if remaining.len() == 0 && spare > 0.0 {
                let area = NativeRect::new(line.rect.x, bottom, line.rect.width, spare)
                    .intersection(paragraph.clip);
                self.hits.push(LineHit::End {
                    area,
                    hit: line.hit_map().end_hit(),
                });
            }
            self.hits.push(LineHit::Paragraph {
                map: line.hit_map(),
                top: line.rect.y,
                clusters,
            });
        }
        Some(())
    }
}

fn convert(
    fonts: &mut Fonts,
    palette: &Palette,
    background: [u8; 3],
    translucency: &mut Translucency,
    (commands, paragraphs): (&[NativePrimitive], &[NativeParagraph]),
    rows: &mut [Row],
    glass: Option<(NativeRect, Color)>,
) -> (Vec<Primitive>, Vec<LineHit>) {
    let mut drawing = Drawing {
        output: Vec::with_capacity(commands.len()),
        hits: Vec::new(),
    };
    let cell = fonts.metrics().cell;
    let mut pending = paragraphs.iter().peekable();
    let mut skip_to = 0;
    for (index, command) in commands.iter().enumerate() {
        if index < skip_to {
            continue;
        }
        if let Some(paragraph) = pending.next_if(|p| p.primitives.start == index)
            && drawing
                .paragraph(paragraph, fonts, palette, background, translucency)
                .is_some()
        {
            skip_to = paragraph.primitives.end;
            continue;
        }
        let Drawing { output, hits } = &mut drawing;
        match command {
            NativePrimitive::Contour { .. }
            | NativePrimitive::Mask { .. }
            | NativePrimitive::Label { .. }
            | NativePrimitive::Accent { .. } => {
                chrome(command, palette, background, cell, rows, output);
            }
            NativePrimitive::Box { .. } => {
                push_box(output, palette, background, translucency, command, glass);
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
                    fill(output, source.intersection(*clip), bg);
                }
                let (parts, colors) = runs(text, base, spans, palette, translucency, backdrop);
                let mut line = fonts.shape_line(&parts, *size, rect.width, rect.height);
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
                placement.draw(output, text, &mut line.glyphs, &colors, backdrop);
                if let Some(source) = replace {
                    let clusters = clusters(line.glyphs, x);
                    if !clusters.is_empty() {
                        hits.push(LineHit::Grid(GridHit {
                            area,
                            source: *source,
                            clusters,
                            text: text.clone(),
                        }));
                    }
                }
            }
        }
    }
    mask(commands, rows, cell);
    (drawing.output, drawing.hits)
}

pub(super) struct SurfaceHits {
    origin: tui_lipan::host::PixelPoint,
    lines: Vec<LineHit>,
}

enum LineHit {
    Grid(GridHit),
    Paragraph {
        map: NativeHitMap,
        top: f32,
        clusters: Vec<NativeCluster>,
    },
    End {
        area: NativeRect,
        hit: tui_lipan::host::NativeTextHit,
    },
}

impl LineHit {
    fn target(&self, x: f32, y: f32, cell: PixelSize) -> Option<(f32, f32, bool)> {
        let (hit, dy) = match self {
            Self::Grid(line) => return line.target(x, y, cell),
            Self::Paragraph { map, top, clusters } => (map.hit_test(x, y, clusters)?, y - top),
            Self::End { area, hit }
                if (area.x..area.x + area.width).contains(&x)
                    && (area.y..area.y + area.height).contains(&y) =>
            {
                (*hit, 0.0)
            }
            Self::End { .. } => return None,
        };
        let width = cell.width as f32;
        let dx = (hit.fraction * width).floor().min(width - 1.0);
        Some((
            f32::from(hit.column) * width + dx,
            f32::from(hit.row) * cell.height as f32 + dy,
            hit.fraction >= 0.5,
        ))
    }
}

struct GridHit {
    area: NativeRect,
    source: NativeRect,
    clusters: Vec<NativeCluster>,
    text: String,
}

fn clusters(glyphs: Vec<LineGlyph>, offset: f32) -> Vec<NativeCluster> {
    glyphs
        .into_iter()
        .filter(|g| !g.advance.is_empty())
        .map(|g| NativeCluster {
            advance: offset + g.advance.start..offset + g.advance.end,
            bytes: g.cluster,
            rtl: g.rtl,
        })
        .collect()
}

impl GridHit {
    fn target(&self, x: f32, y: f32, cell: PixelSize) -> Option<(f32, f32, bool)> {
        let r = self.area;
        if !(r.x..r.x + r.width).contains(&x) || !(r.y..r.y + r.height).contains(&y) {
            return None;
        }
        // Leading and trailing space still belong to the allocated line. Pick by
        // visual distance so the same rule works for mixed-direction runs.
        let distance = |c: &NativeCluster| (x - c.advance.end).max(c.advance.start - x);
        let cluster = self
            .clusters
            .iter()
            .find(|c| c.advance.contains(&x))
            .or_else(|| {
                self.clusters
                    .iter()
                    .min_by(|a, b| distance(a).total_cmp(&distance(b)))
            })?;
        let fraction = ((x - cluster.advance.start)
            / (cluster.advance.end - cluster.advance.start))
            .clamp(0.0, 1.0);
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
            (dx / cell.width as f32).fract() >= 0.5,
        ))
    }
}

impl FrameScene {
    pub(super) fn update_primitives(
        &mut self,
        fonts: &mut Fonts,
        host: &super::HostSurface<'_>,
        frame_bg: [u8; 3],
        translucency: &mut Translucency,
        surface: &mut super::RenderSurface,
    ) {
        let commands = host.primitives;
        let glass = host.glass.map(|g| g.cells);
        let panel = commands.iter().find_map(|command| match command {
            NativePrimitive::Contour { rect, .. } => Some(*rect),
            _ => None,
        });
        if let Some(rect) = panel {
            let mut contour = pixels(rect);
            contour.origin.x = contour
                .origin
                .x
                .saturating_add(surface.origin.x.round() as i32);
            contour.origin.y = contour
                .origin
                .y
                .saturating_add(surface.origin.y.round() as i32);
            surface.chrome_box = Some(contour);
        }
        let cell = fonts.metrics().cell;
        let origin = host.input_origin(tui_lipan::host::PixelSize {
            width: cell.width,
            height: cell.height,
        });
        // The compositor may move a retained surface without changing its ink.
        if let Some(hits) = self.hits.get_mut(&surface.id) {
            hits.origin = origin;
        }
        match &surface.damage {
            super::RenderDamage::Full => {
                let (primitives, hits) = convert(
                    fonts,
                    &self.palette,
                    frame_bg,
                    translucency,
                    (commands, host.paragraphs),
                    &mut surface.rows,
                    panel.zip(glass),
                );
                surface.primitives = primitives;
                if hits.is_empty() {
                    self.hits.remove(&surface.id);
                } else {
                    self.hits.insert(
                        surface.id,
                        SurfaceHits {
                            origin,
                            lines: hits,
                        },
                    );
                }
            }
            super::RenderDamage::Rows(dirty) => {
                // The list can be unchanged while the glyphs it references change.
                let cell = fonts.metrics().cell;
                let labels = surface
                    .primitives
                    .iter_mut()
                    .filter_map(|op| match &mut op.ink {
                        PrimitiveInk::Label(label) => Some(label),
                        _ => None,
                    });
                let sources = commands.iter().filter_map(|c| match c {
                    NativePrimitive::Label { rect, offset_x, .. } => Some((*rect, *offset_x)),
                    _ => None,
                });
                for (label, (rect, offset)) in labels.zip(sources) {
                    if dirty.binary_search(&label.row).is_ok() {
                        lift_label(&mut surface.rows, cell, rect, offset, label);
                    }
                }
                mask(commands, &mut surface.rows, cell);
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
            if let Some(hits) = self.hits.get(&surface.id)
                && let Some((tx, ty, trailing)) = hits
                    .lines
                    .iter()
                    .rev()
                    .find_map(|line| line.target(x, y, cell))
            {
                let tx = hits.origin.x as f32 + tx;
                let ty = hits.origin.y as f32 + ty;
                // Overscan belongs to the scrolling surface, never to its neighbours.
                if !(0.0..clip.size.width as f32)
                    .contains(&(tx + self.content_origin.x as f32 - clip.origin.x as f32))
                    || !(0.0..clip.size.height as f32)
                        .contains(&(ty + self.content_origin.y as f32 - clip.origin.y as f32))
                {
                    break;
                }
                let (tx, ty) = (tx as u32, ty as u32);
                pointer.set_text_hit(trailing);
                pointer.column = (tx / cell.width) as u16;
                pointer.row = (ty / cell.height) as u16;
                pointer.sub_cell = Some(((tx % cell.width) as u16, (ty % cell.height) as u16));
                break;
            }
            // Lifting border ink removes the cell backgrounds. Preserve the
            // original grid hit zones over shaped text on a lower surface.
            if surface.primitives.iter().any(|op| {
                let r = op.clip;
                matches!(
                    op.ink,
                    PrimitiveInk::Label(_) | PrimitiveInk::Accent { .. } | PrimitiveInk::Box { .. }
                ) && (0.0..r.size.width as f32).contains(&(x - r.origin.x as f32))
                    && (0.0..r.size.height as f32).contains(&(y - r.origin.y as f32))
            }) {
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
    fn lifted_label_keeps_reversed_mark_and_hover_underline() {
        use tui_lipan_desktop_render::{BackgroundRun, Decoration, DecorationKind};
        let paper = Rgba([30, 31, 32, 255]);
        let mark = Rgba([234, 20, 7, 255]);
        let mut rows = [Row {
            backgrounds: vec![
                BackgroundRun {
                    columns: 0..3,
                    color: paper,
                    glass: None,
                },
                BackgroundRun {
                    columns: 3..4,
                    color: mark,
                    glass: None,
                },
            ],
            decorations: vec![Decoration {
                columns: 1..3,
                color: mark,
                kind: DecorationKind::Underline,
            }],
            ..Row::default()
        }];
        let mut label = Label {
            row: 0,
            content: Row::default(),
            background: paper,
            footer: false,
            overlay: false,
            outline: Outline::None,
        };
        lift_label(
            &mut rows,
            PixelSize {
                width: 10,
                height: 20,
            },
            NativeRect::new(10., 0., 30., 20.),
            10.,
            &mut label,
        );
        assert_eq!(label.content.backgrounds.len(), 1);
        assert_eq!(label.content.backgrounds[0].columns, 4..5);
        assert_eq!(label.content.decorations[0].columns, 2..4);
        assert!(rows[0].decorations.is_empty());
    }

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
            (&[text], &[]),
            &mut [],
            None,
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
    fn middle_of_a_ligature_has_its_own_selection_clip_in_both_directions() {
        let mut fonts = test_fonts();
        let paper = Rgba([0, 0, 0, 255]);
        let highlight = Rgba([24, 63, 134, 255]);
        let run = |end, background| RunColors {
            end,
            background: Some(background),
            ink: Rgba([255; 4]),
        };
        let colors = [run(1, paper), run(2, highlight), run(3, paper)];
        let rect = NativeRect::new(0., 0., 60., 20.);
        let place = LinePlacement {
            cell: fonts.metrics().cell,
            area: rect,
            rect,
            x: 0.,
        };
        let part = LineSpan {
            text: "f",
            style: FaceStyle::Regular,
            monospace: true,
        };
        let mut line = fonts.shape_line(&[part], 14., 60., 20.);
        // Model the output of a shaper that keeps ffi together without
        // depending on a particular version of an installed font.
        let glyph = &mut line.glyphs[0];
        glyph.cluster = 0..3;
        glyph.advance = 3.0..30.0;
        for rtl in [false, true] {
            glyph.rtl = rtl;
            let mut output = Vec::new();
            place.draw(
                &mut output,
                "ffi",
                std::slice::from_mut(glyph),
                &colors,
                Some(paper),
            );
            let ink: Vec<_> = output
                .iter()
                .filter_map(|op| match op.ink {
                    PrimitiveInk::Text {
                        background: Some(bg),
                        ..
                    } if bg == highlight => Some(op.clip),
                    _ => None,
                })
                .collect();
            assert_eq!(ink, [pixels(NativeRect::new(12., 0., 9., 20.))]);
            assert!(output.iter().any(
                |op| matches!(op.ink,PrimitiveInk::Box{color,..} if color==highlight)
                    && op.clip == ink[0]
            ));
        }
    }

    #[test]
    fn drag_across_alignment_space_stays_on_the_visual_edge_cluster() {
        let cell = PixelSize {
            width: 10,
            height: 20,
        };
        let mut line = GridHit {
            area: NativeRect::new(0.0, 0.0, 200.0, 20.0),
            source: NativeRect::new(0.0, 0.0, 200.0, 20.0),
            text: "abcdefghijklmnopqrst".to_owned(),
            clusters: vec![
                NativeCluster {
                    advance: 10.0..15.0,
                    bytes: 0..1,
                    rtl: false,
                },
                NativeCluster {
                    advance: 105.0..110.0,
                    bytes: 19..20,
                    rtl: false,
                },
            ],
        };
        let target = |line: &GridHit, x| line.target(x, 4.0, cell).map(|p| p.0 as u32);
        assert_eq!(target(&line, 109.0), Some(198));
        assert_eq!(target(&line, 110.0), Some(199));
        assert_eq!(target(&line, 190.0), Some(199));
        assert_eq!(target(&line, 200.0), None);
        line.clusters = vec![
            NativeCluster {
                advance: 105.0..110.0,
                bytes: 0..1,
                rtl: true,
            },
            NativeCluster {
                advance: 10.0..15.0,
                bytes: 19..20,
                rtl: true,
            },
        ];
        assert_eq!(target(&line, 1.0), Some(199));
        assert_eq!(target(&line, 190.0), Some(0));
    }
}
