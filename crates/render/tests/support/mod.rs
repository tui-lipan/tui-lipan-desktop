//! Building scenes and drawing them offscreen.
#![allow(
    dead_code,
    clippy::expect_used,
    clippy::print_stderr,
    reason = "test code, and each test file uses part of it"
)]

use std::{env, fs, ops::Range, path::Path};

use tui_lipan_desktop_render::{
    AdapterChoice, BackgroundRun, Cursor, CursorShape, Damage, Decoration, DecorationKind, Glyph,
    PixelPoint, Pixels, Renderer, Rgba, Row, Scene, Surface, SurfaceId,
};
use tui_lipan_desktop_text::{
    FaceStyle, FontConfig, Fonts, LogicalPx, PixelOffset, PixelRect, PixelSize, ScaleFactor,
    ShapeCell,
};

pub(crate) fn rgb(hex: u32) -> Rgba {
    let [_, red, green, blue] = hex.to_be_bytes();
    Rgba([red, green, blue, 255])
}

/// CI must find a software adapter. Elsewhere the system's adapter stands in when there is none; a
/// test is never skipped.
pub(crate) fn renderer() -> Renderer {
    match Renderer::offscreen(AdapterChoice::Software) {
        Ok(renderer) => renderer,
        Err(error) if env::var_os("CI").is_some() => {
            panic!("CI needs a software GPU (mesa-vulkan-drivers): {error}")
        }
        Err(error) => {
            eprintln!("no software GPU ({error}), using the system's");
            Renderer::offscreen(AdapterChoice::System).expect("tests need some GPU")
        }
    }
}

/// The committed fonts at 16 logical pixels.
pub(crate) fn fonts(scale: f64) -> Fonts {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../text/tests/fonts");
    let files = [
        "JetBrainsMono-Regular.ttf",
        "JetBrainsMono-Bold.ttf",
        "NotoColorEmoji.ttf",
    ];
    let config = FontConfig {
        families: vec!["JetBrains Mono".to_owned()],
        size: LogicalPx(16.0),
        ..FontConfig::default()
    };
    let data = files.map(|file| fs::read(directory.join(file)).expect("test font"));
    Fonts::with_font_data(config, ScaleFactor(scale), data).expect("fonts")
}

/// Builds a row. Colors and text are added left to right or in any order.
#[derive(Default)]
pub(crate) struct Line(pub(crate) Row);

impl Line {
    pub(crate) fn background(mut self, columns: Range<u16>, color: Rgba) -> Self {
        self.0.backgrounds.push(BackgroundRun { columns, color });
        self
    }

    /// Text of graphemes one `char` long, each `width` cells wide.
    pub(crate) fn text(
        mut self,
        fonts: &mut Fonts,
        column: u16,
        width: u8,
        style: FaceStyle,
        text: &str,
        color: Rgba,
    ) -> Self {
        let graphemes: Vec<String> = text.chars().map(String::from).collect();
        let cells: Vec<ShapeCell<'_>> = (graphemes.iter().zip(0..))
            .map(|(grapheme, index)| ShapeCell {
                column: column + index * u16::from(width),
                width,
                grapheme,
                style,
            })
            .collect();
        let mut placed = Vec::new();
        fonts.shape(&cells, &mut placed);
        let glyphs = placed.into_iter().map(|placed| Glyph { placed, color });
        self.0.glyphs.extend(glyphs);
        self
    }

    pub(crate) fn regular(self, fonts: &mut Fonts, column: u16, text: &str, color: Rgba) -> Self {
        self.text(fonts, column, 1, FaceStyle::Regular, text, color)
    }

    /// Moves the text up, into the row above.
    pub(crate) fn raised(mut self, pixels: i32) -> Self {
        for glyph in &mut self.0.glyphs {
            glyph.placed.offset.y -= pixels;
        }
        self
    }

    pub(crate) fn decoration(
        mut self,
        kind: DecorationKind,
        columns: Range<u16>,
        color: Rgba,
    ) -> Self {
        self.0.decorations.push(Decoration {
            kind,
            columns,
            color,
        });
        self
    }
}

/// A scene of `columns` by `rows` cells and no surfaces.
pub(crate) fn scene(fonts: &Fonts, columns: u32, rows: u32, background: Rgba) -> Scene {
    let metrics = fonts.metrics();
    Scene {
        size: PixelSize {
            width: metrics.cell.width * columns,
            height: metrics.cell.height * rows,
        },
        metrics,
        background,
        surfaces: Vec::new(),
        cursor: None,
    }
}

/// Adds an opaque surface at a window position, clipped to the window.
pub(crate) fn add(scene: &mut Scene, id: u64, at: (f32, f32), columns: u16, lines: Vec<Line>) {
    scene.surfaces.push(Surface {
        id: SurfaceId(id),
        origin: PixelPoint { x: at.0, y: at.1 },
        clip: PixelRect {
            origin: PixelOffset::default(),
            size: scene.size,
        },
        opacity: 1.0,
        columns,
        rows: lines.into_iter().map(|line| line.0).collect(),
        damage: Damage::Full,
    });
}

pub(crate) fn cursor(row: u16, columns: Range<u16>, shape: CursorShape, color: Rgba) -> Cursor {
    Cursor {
        surface: SurfaceId(1),
        row,
        columns,
        shape,
        color,
    }
}

pub(crate) fn draw(renderer: &mut Renderer, fonts: &mut Fonts, scene: &Scene) -> Pixels {
    renderer.render(scene, fonts, || {}).expect("drawn");
    renderer.pixels().expect("pixels")
}
