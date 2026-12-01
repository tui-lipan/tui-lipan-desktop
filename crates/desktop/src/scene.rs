use tui_lipan::capture::{CapturedFrame, CursorShape as CaptureCursorShape, UnderlineStyle};
use tui_lipan::style::Color;
use tui_lipan_desktop_render::{
    BackgroundRun, Cursor, CursorShape, Damage, Decoration, DecorationKind, Glyph, PixelPoint,
    Rgba, Row, Scene, Surface, SurfaceId,
};
use tui_lipan_desktop_text::{
    CellMetrics, FaceStyle, FontError, Fonts, PixelOffset, PixelRect, PixelSize, ScaleFactor,
    ShapeCell,
};

use crate::captured::{CellSpan, changed_rows, spans};
use crate::palette::{Palette, with_alpha};

const CONTENT: SurfaceId = SurfaceId(1);

/// Translates the milestone 1 capture format into a single retained renderer surface.
pub struct CaptureScene {
    fonts: Fonts,
    palette: Palette,
    previous: Option<(CapturedFrame, Scene)>,
}

impl CaptureScene {
    pub fn new(fonts: Fonts, palette: Palette) -> Self {
        Self {
            fonts,
            palette,
            previous: None,
        }
    }

    pub fn metrics(&self) -> CellMetrics {
        self.fonts.metrics()
    }

    pub fn set_scale(&mut self, scale: ScaleFactor) -> Result<(), FontError> {
        self.fonts.set_scale(scale)?;
        self.invalidate();
        Ok(())
    }

    pub fn invalidate(&mut self) {
        self.previous = None;
    }

    pub fn differs(&self, frame: &CapturedFrame, size: PixelSize) -> bool {
        self.previous
            .as_ref()
            .is_none_or(|(last, scene)| scene.size != size || last != frame)
    }

    /// Convert one frame. Call this at presentation time so row damage is relative to the last draw.
    pub fn update(&mut self, frame: CapturedFrame, size: PixelSize) {
        let old = self.previous.take();
        let metrics = self.fonts.metrics();
        let mut scene = match old {
            Some((last, scene)) if same_grid(&last, &frame) && scene.size == size => {
                self.update_rows(scene, &last, &frame)
            }
            _ => self.full_scene(&frame, size, metrics),
        };
        scene.cursor = cursor(&frame, &self.palette);
        self.previous = Some((frame, scene));
    }

    pub fn rendering(&mut self) -> Option<(&Scene, &mut Fonts)> {
        self.previous
            .as_ref()
            .map(|(_, scene)| (scene, &mut self.fonts))
    }

    /// Tell the converter the renderer accepted the scene's damage.
    pub fn submitted(&mut self) {
        if let Some((_, scene)) = &mut self.previous {
            scene.surfaces[0].damage = Damage::None;
        }
    }

    fn full_scene(
        &mut self,
        frame: &CapturedFrame,
        size: PixelSize,
        metrics: CellMetrics,
    ) -> Scene {
        let rows = (0..frame.height)
            .map(|y| make_row(frame.row(y), &self.palette, &mut self.fonts))
            .collect();
        Scene {
            size,
            metrics,
            background: Rgba(with_alpha(self.palette.background, 255)),
            surfaces: vec![Surface {
                id: CONTENT,
                origin: PixelPoint { x: 0.0, y: 0.0 },
                clip: PixelRect {
                    origin: PixelOffset::default(),
                    size,
                },
                opacity: 1.0,
                columns: frame.width,
                rows,
                damage: Damage::Full,
            }],
            cursor: None,
        }
    }

    fn update_rows(
        &mut self,
        mut scene: Scene,
        last: &CapturedFrame,
        frame: &CapturedFrame,
    ) -> Scene {
        let surface = &mut scene.surfaces[0];
        let dirty: Vec<_> = changed_rows(last, frame).collect();
        for &y in &dirty {
            surface.rows[usize::from(y)] = make_row(frame.row(y), &self.palette, &mut self.fonts);
        }
        surface.damage = if dirty.is_empty() {
            Damage::None
        } else {
            Damage::Rows(dirty)
        };
        scene
    }
}

fn same_grid(last: &CapturedFrame, frame: &CapturedFrame) -> bool {
    last.width == frame.width && last.height == frame.height
}

fn make_row(
    cells: &[tui_lipan::capture::CapturedCell],
    palette: &Palette,
    fonts: &mut Fonts,
) -> Row {
    let mut row = Row::default();
    let mut run = ShapeRun::default();
    let mut placed = Vec::new();
    let mut strikethrough = Vec::new();
    for span in spans(cells) {
        let colors = palette.cell(span.cell);
        let style = face(&span);
        let fg = Rgba(colors.fg);
        let columns = span.column..span.column + u16::from(span.width);
        add_background(&mut row, columns.clone(), Rgba(colors.bg));
        if let Some(style) = span.cell.modifiers.underline {
            add_decoration(
                &mut row.decorations,
                columns.clone(),
                underline_kind(style),
                Rgba(colors.underline),
            );
        }
        if span.cell.modifiers.strikethrough {
            add_decoration(
                &mut strikethrough,
                columns,
                DecorationKind::Strikethrough,
                fg,
            );
        }
        if run.style != Some((style, fg)) {
            run.flush(fonts, &mut placed, &mut row);
            run.style = Some((style, fg));
        }
        run.cells.push(ShapeCell {
            column: span.column,
            width: span.width,
            grapheme: span.symbol,
            style,
        });
    }
    run.flush(fonts, &mut placed, &mut row);
    row.decorations.extend(strikethrough);
    row
}

fn face(span: &CellSpan<'_>) -> FaceStyle {
    let mods = &span.cell.modifiers;
    match (mods.bold, mods.italic) {
        (false, false) => FaceStyle::Regular,
        (true, false) => FaceStyle::Bold,
        (false, true) => FaceStyle::Italic,
        (true, true) => FaceStyle::BoldItalic,
    }
}

#[derive(Default)]
struct ShapeRun<'a> {
    style: Option<(FaceStyle, Rgba)>,
    cells: Vec<ShapeCell<'a>>,
}

impl ShapeRun<'_> {
    fn flush(
        &mut self,
        fonts: &mut Fonts,
        placed: &mut Vec<tui_lipan_desktop_text::PlacedGlyph>,
        row: &mut Row,
    ) {
        if let Some((_, color)) = self.style {
            fonts.shape(&self.cells, placed);
            row.glyphs
                .extend(placed.drain(..).map(|placed| Glyph { placed, color }));
            self.cells.clear();
        }
    }
}

fn add_background(row: &mut Row, columns: std::ops::Range<u16>, color: Rgba) {
    if let Some(last) = row.backgrounds.last_mut()
        && last.color == color
    {
        last.columns.end = columns.end;
        return;
    }
    row.backgrounds.push(BackgroundRun { columns, color });
}

fn underline_kind(style: UnderlineStyle) -> DecorationKind {
    match style {
        UnderlineStyle::Single => DecorationKind::Underline,
        UnderlineStyle::Double => DecorationKind::DoubleUnderline,
        UnderlineStyle::Curly => DecorationKind::CurlyUnderline,
        UnderlineStyle::Dotted => DecorationKind::DottedUnderline,
        UnderlineStyle::Dashed => DecorationKind::DashedUnderline,
    }
}

fn add_decoration(
    runs: &mut Vec<Decoration>,
    columns: std::ops::Range<u16>,
    kind: DecorationKind,
    color: Rgba,
) {
    if let Some(previous) = runs.last_mut()
        && previous.columns.end == columns.start
        && previous.kind == kind
        && previous.color == color
    {
        previous.columns.end = columns.end;
        return;
    }
    runs.push(Decoration {
        columns,
        kind,
        color,
    });
}

fn cursor(frame: &CapturedFrame, palette: &Palette) -> Option<Cursor> {
    let cursor = frame
        .cursor
        .as_ref()
        .filter(|c| c.visible && c.x < frame.width && c.y < frame.height)?;
    let cell = spans(frame.row(cursor.y))
        .find(|span| (span.column..span.column + u16::from(span.width)).contains(&cursor.x))?;
    let colors = palette.cell(cell.cell);
    let [r, g, b, _] = colors.fg;
    let shape = match cursor.shape {
        CaptureCursorShape::Block => CursorShape::Block {
            text: Rgba(colors.bg),
        },
        CaptureCursorShape::HollowBlock => CursorShape::Hollow,
        CaptureCursorShape::Bar => CursorShape::Bar,
        CaptureCursorShape::Underline => CursorShape::Underline,
    };
    Some(Cursor {
        surface: CONTENT,
        row: cursor.y,
        columns: cell.column..cell.column + u16::from(cell.width),
        shape,
        color: Rgba(with_alpha(
            palette.resolve(cursor.color.unwrap_or(Color::Reset), [r, g, b], false),
            255,
        )),
    })
}

#[cfg(test)]
mod tests {
    use tui_lipan::capture::{CapturedCell, CellModifiers, CursorState};
    use tui_lipan::style::Rect;
    use tui_lipan_desktop_text::FontConfig;

    use super::*;

    #[test]
    fn cursor_only_motion_preserves_cell_rows_and_color_changes_dirty_one_row()
    -> Result<(), FontError> {
        let fonts = Fonts::with_font_data(
            FontConfig::default(),
            ScaleFactor(1.0),
            [include_bytes!("../../text/tests/fonts/JetBrainsMono-Regular.ttf").to_vec()],
        )?;
        let mut scene = CaptureScene::new(fonts, Palette::default());
        let size = PixelSize {
            width: 48,
            height: 48,
        };
        let empty = CapturedCell {
            symbol: " ".into(),
            fg: Color::Reset,
            bg: Color::Reset,
            underline_color: Color::Reset,
            modifiers: CellModifiers::default(),
        };
        let mut frame = CapturedFrame {
            viewport: Rect {
                x: 0,
                y: 0,
                w: 2,
                h: 2,
            },
            width: 2,
            height: 2,
            cells: vec![empty; 4],
            cursor: Some(CursorState::new(0, 0)),
            images: Vec::new(),
        };
        scene.update(frame.clone(), size);
        assert_eq!(damage(&mut scene), Damage::Full);
        scene.submitted();
        frame.cursor = Some(CursorState::new(1, 0));
        assert!(scene.differs(&frame, size));
        scene.update(frame.clone(), size);
        assert_eq!(damage(&mut scene), Damage::None);
        frame.cells[3].bg = Color::Rgb(7, 8, 9);
        scene.update(frame, size);
        assert_eq!(damage(&mut scene), Damage::Rows(vec![1]));
        Ok(())
    }

    fn damage(capture: &mut CaptureScene) -> Damage {
        let Some((scene, _)) = capture.rendering() else {
            panic!("capture did not create a scene");
        };
        scene.surfaces[0].damage.clone()
    }
}
