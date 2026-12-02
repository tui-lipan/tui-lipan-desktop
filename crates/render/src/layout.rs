//! Where a scene's cells, lines and ink land, in window pixels.

use std::ops::Range;

use tui_lipan_desktop_text::{CellMetrics, PixelOffset, PixelRect, PixelSize};

use crate::{
    area::Area,
    scene::{Decoration, DecorationKind, Glyph, Row, Surface},
};

/// The image of a glyph: its offset from the glyph's cell, and its size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Extent {
    pub(crate) offset: PixelOffset,
    pub(crate) size: PixelSize,
}

/// The whole pixel a surface is drawn at.
pub(crate) fn origin(surface: &Surface) -> PixelOffset {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "saturates, and a surface out there is clipped away"
    )]
    let whole = |value: f32| (value + 0.5).floor() as i32;
    PixelOffset {
        x: whole(surface.origin.x),
        y: whole(surface.origin.y),
    }
}

/// `rect`, in surface pixels, in the window of a surface drawn at `origin`.
pub(crate) fn shifted(rect: PixelRect, origin: PixelOffset) -> Area {
    Area::at(
        origin.x.saturating_add(rect.origin.x),
        origin.y.saturating_add(rect.origin.y),
        rect.size.width,
        rect.size.height,
    )
}

/// The opacity to draw a surface with, in 0 to 1.
pub(crate) fn opacity(surface: &Surface) -> f32 {
    if surface.opacity.is_nan() {
        0.0
    } else {
        surface.opacity.clamp(0.0, 1.0)
    }
}

fn pixels(value: u32) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

fn cell_origin_at(
    origin: PixelOffset,
    row: usize,
    column: u16,
    metrics: &CellMetrics,
) -> PixelOffset {
    let row = i32::try_from(row).unwrap_or(i32::MAX);
    let across = i32::from(column).saturating_mul(pixels(metrics.cell.width));
    PixelOffset {
        x: origin.x.saturating_add(across),
        y: (origin.y).saturating_add(row.saturating_mul(pixels(metrics.cell.height))),
    }
}

fn cells_at(origin: PixelOffset, row: usize, columns: &Range<u16>, metrics: &CellMetrics) -> Area {
    let start = cell_origin_at(origin, row, columns.start, metrics);
    let end = cell_origin_at(origin, row, columns.end, metrics);
    Area::at(
        start.x,
        start.y,
        u32::try_from(end.x.saturating_sub(start.x)).unwrap_or(0),
        metrics.cell.height,
    )
}

pub(crate) fn cells(
    surface: &Surface,
    row: usize,
    columns: &Range<u16>,
    metrics: &CellMetrics,
) -> Area {
    cells_at(origin(surface), row, columns, metrics)
}

/// The cell of a surface that covers a window pixel.
pub(crate) fn cell_at(
    surface: &Surface,
    x: i32,
    y: i32,
    metrics: &CellMetrics,
) -> Option<(usize, u16)> {
    let origin = origin(surface);
    let across = u32::try_from(x.checked_sub(origin.x)?).ok()?;
    let down = u32::try_from(y.checked_sub(origin.y)?).ok()?;
    let column = u16::try_from(across.checked_div(metrics.cell.width)?).ok()?;
    let row = usize::try_from(down.checked_div(metrics.cell.height)?).ok()?;
    (column < surface.columns && row < surface.rows.len()).then_some((row, column))
}

fn glyph_at(
    origin: PixelOffset,
    row: usize,
    glyph: &Glyph,
    extent: Extent,
    metrics: &CellMetrics,
) -> Area {
    let cell = cell_origin_at(origin, row, glyph.placed.column, metrics);
    let place =
        |cell: i32, placed: i32, image: i32| cell.saturating_add(placed).saturating_add(image);
    Area::at(
        place(cell.x, glyph.placed.offset.x, extent.offset.x),
        place(cell.y, glyph.placed.offset.y, extent.offset.y),
        extent.size.width,
        extent.size.height,
    )
}

pub(crate) fn glyph(
    surface: &Surface,
    row: usize,
    glyph: &Glyph,
    extent: Extent,
    metrics: &CellMetrics,
) -> Area {
    glyph_at(origin(surface), row, glyph, extent, metrics)
}

fn lines_at(
    origin: PixelOffset,
    row: usize,
    decoration: &Decoration,
    metrics: &CellMetrics,
) -> [Option<Area>; 2] {
    let cells = cells_at(origin, row, &decoration.columns, metrics);
    let line = |top: u32, height: u32| {
        // Lines stay inside their row: the row below would paint over the rest.
        let top = top.min(metrics.cell.height.saturating_sub(height));
        let top = cells.top.saturating_add_unsigned(top);
        Area {
            top,
            bottom: top.saturating_add_unsigned(height),
            ..cells
        }
    };
    let position = metrics.underline_position;
    let thickness = metrics.underline_thickness.max(1);
    match decoration.kind {
        DecorationKind::Underline
        | DecorationKind::DottedUnderline
        | DecorationKind::DashedUnderline => [Some(line(position, thickness)), None],
        DecorationKind::DoubleUnderline => {
            // One line above the single underline's place and one below it.
            let height = 3 * thickness;
            let top = line(position.saturating_sub(thickness), height);
            let first = Area {
                bottom: top.top.saturating_add_unsigned(thickness),
                ..top
            };
            let second = Area {
                top: top.bottom.saturating_sub_unsigned(thickness),
                ..top
            };
            [Some(first), Some(second)]
        }
        DecorationKind::CurlyUnderline => [Some(line(position, curl_height(metrics))), None],
        DecorationKind::Strikethrough => [
            Some(line(
                metrics.strikethrough_position,
                metrics.strikethrough_thickness.max(1),
            )),
            None,
        ],
    }
}

/// The lines a decoration consists of. A second line only for double underlines.
pub(crate) fn lines(
    surface: &Surface,
    row: usize,
    decoration: &Decoration,
    metrics: &CellMetrics,
) -> [Option<Area>; 2] {
    lines_at(origin(surface), row, decoration, metrics)
}

/// Full height of a curly underline: one wave per cell, as tall as a cell is wide over pi.
fn curl_height(metrics: &CellMetrics) -> u32 {
    let thickness = metrics.underline_thickness.max(1);
    let swing = (metrics.cell.width * 113 + 177) / 355;
    thickness + swing.max(thickness)
}

/// Everything a row may draw, in surface-local pixels relative to `(0, 0)`.
pub(crate) fn row_area_local(
    index: usize,
    row: &Row,
    metrics: &CellMetrics,
    extent: &mut dyn FnMut(&Glyph) -> Option<Extent>,
) -> Area {
    let zero = PixelOffset { x: 0, y: 0 };
    let backgrounds = (row.backgrounds.iter())
        .map(|run| cells_at(zero, index, &run.columns, metrics))
        .fold(Area::default(), Area::union);
    let decorated = (row.decorations.iter())
        .flat_map(|decoration| lines_at(zero, index, decoration, metrics))
        .flatten()
        .fold(backgrounds, Area::union);
    row.glyphs
        .iter()
        .filter_map(|item| Some(glyph_at(zero, index, item, extent(item)?, metrics)))
        .fold(decorated, Area::union)
}

/// Whether every glyph and curly line of a row starts on an opaque background of that row.
pub(crate) fn covers_glyphs(row: &Row) -> bool {
    let covered = |column: u16| {
        row.background(column)
            .is_some_and(|color| color.0[3] == u8::MAX)
    };
    row.glyphs.iter().all(|glyph| covered(glyph.placed.column))
        && row
            .decorations
            .iter()
            .filter(|decoration| decoration.kind == DecorationKind::CurlyUnderline)
            .all(|decoration| decoration.columns.clone().all(covered))
}
