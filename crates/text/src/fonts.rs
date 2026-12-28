//! The entry point: from cells to placed glyphs to pixels.

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use cosmic_text::harfrust::{Feature, Tag, UnicodeBuffer};
use lru::LruCache;

use crate::config::{FontConfig, FontError, IconSpan, Ligatures};
use crate::discovery::{SystemFontSnapshot, SystemFonts, system_database};
use crate::face::ShapedGlyph;
use crate::fit::symbol_rule;
use crate::geometry::{CellMetrics, PixelOffset, ScaleFactor};
use crate::glyph::{
    FaceId, FaceStyle, Fit, GlyphImage, GlyphKey, GlyphSource, PlacedGlyph, ShapeCell,
};
use crate::library::{Choice, Library, Paint, Role};
use crate::raster::{Rasterizer, Target};
use crate::sprite::{rasterize_sprite, sprite_supported};
use crate::unicode;
mod line;
pub use line::{LineGlyph, LineSpan, ShapedLine};

/// Cells remembered per style and width.
const CELL_CACHE: NonZeroUsize = NonZeroUsize::new(4096).unwrap();
/// Runs remembered per style.
const RUN_CACHE: NonZeroUsize = NonZeroUsize::new(1024).unwrap();
/// Printable non-space ASCII characters per face style.
const ASCII_COUNT: usize = (b'~' - b'!' + 1) as usize;

/// Finds, shapes and rasterizes the glyphs of a cell grid.
pub struct Fonts {
    config: FontConfig,
    library: Library,
    discovery_snapshot: Option<SystemFontSnapshot>,
    primary: FaceId,
    target: Target,
    epoch: u64,
    rasterizer: Rasterizer,
    features: Vec<Feature>,
    choices: ByStyle<LruCache<Box<str>, Option<Choice>>>,
    ascii: Box<[Option<Box<[Part]>>]>,
    cells: HashMap<CellClass, LruCache<Box<str>, Rc<[Part]>>>,
    runs: ByStyle<LruCache<Box<str>, Rc<[Part]>>>,
    buffer: UnicodeBuffer,
    shaped: Vec<ShapedGlyph>,
}

type ByStyle<T> = HashMap<FaceStyle, T>;

/// Everything but the grapheme that decides how a cell is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct CellClass {
    style: FaceStyle,
    width: u8,
    /// The cells an icon may use.
    icon_width: u8,
}

/// A glyph of a cell or a run.
#[derive(Debug, Clone, Copy)]
struct Part {
    source: GlyphSource,
    /// The cell it belongs to, counted from the start of the run.
    cell: u16,
    offset: PixelOffset,
}

impl Fonts {
    /// Sets up the configured fonts, with the ones installed on the system behind them.
    pub fn new(config: FontConfig, scale: ScaleFactor) -> Result<Self, FontError> {
        let library = Library::system(&config, system_database());
        Self::with_library(config, scale, library, None)
    }

    /// Set up fonts using the system faces discovered by a shared catalog.
    pub fn with_system_fonts(
        config: FontConfig,
        scale: ScaleFactor,
        system_fonts: &SystemFonts,
    ) -> Result<Self, FontError> {
        Self::with_system_font_snapshot(config, scale, &system_fonts.snapshot())
    }

    /// Set up fonts from a previously captured system font catalog.
    pub fn with_system_font_snapshot(
        config: FontConfig,
        scale: ScaleFactor,
        snapshot: &SystemFontSnapshot,
    ) -> Result<Self, FontError> {
        let library = Library::system(&config, (*snapshot.0).clone());
        Self::with_library(config, scale, library, Some(snapshot.clone()))
    }

    /// Whether this renderer uses the current discovery snapshot.
    pub fn uses_system_fonts(&self, system_fonts: &SystemFonts) -> bool {
        self.discovery_snapshot.as_ref() == Some(&system_fonts.snapshot())
    }

    /// Sets up fonts from font files in memory, and no others, so the result is the same on every
    /// machine.
    pub fn with_font_data(
        config: FontConfig,
        scale: ScaleFactor,
        fonts: impl IntoIterator<Item = Vec<u8>>,
    ) -> Result<Self, FontError> {
        let library = Library::given(&config, fonts);
        Self::with_library(config, scale, library, None)
    }

    fn with_library(
        config: FontConfig,
        scale: ScaleFactor,
        mut library: Library,
        discovery_snapshot: Option<SystemFontSnapshot>,
    ) -> Result<Self, FontError> {
        let primary = library.primary()?;
        let target = target(&config, scale, &mut library, primary)?;
        let features = config
            .features
            .iter()
            .map(|feature| Feature::new(Tag::new(&feature.tag), feature.value, ..))
            .collect();
        Ok(Self {
            config,
            library,
            discovery_snapshot,
            primary,
            target,
            epoch: next_epoch(),
            rasterizer: Rasterizer::default(),
            features,
            choices: HashMap::new(),
            ascii: vec![None; 4 * ASCII_COUNT].into_boxed_slice(),
            cells: HashMap::new(),
            runs: HashMap::new(),
            buffer: UnicodeBuffer::new(),
            shaped: Vec::new(),
        })
    }

    /// Create an independent font configuration using the same discovered faces.
    pub fn reconfigured(&self, config: FontConfig, scale: ScaleFactor) -> Result<Self, FontError> {
        let library = self.library.reconfigured(&config);
        Self::with_library(config, scale, library, self.discovery_snapshot.clone())
    }

    /// The current em size in logical pixels.
    pub fn size(&self) -> crate::geometry::LogicalPx {
        self.config.size
    }

    /// Change the em size without repeating font discovery. Earlier glyph keys expire.
    pub fn set_size(
        &mut self,
        size: crate::geometry::LogicalPx,
        scale: ScaleFactor,
    ) -> Result<(), FontError> {
        let mut config = self.config.clone();
        config.size = size;
        self.target = target(&config, scale, &mut self.library, self.primary)?;
        self.config = config;
        self.clear_size_caches();
        Ok(())
    }

    /// Changes the display scale. Glyph keys from before are no longer valid.
    pub fn set_scale(&mut self, scale: ScaleFactor) -> Result<(), FontError> {
        self.target = target(&self.config, scale, &mut self.library, self.primary)?;
        self.clear_size_caches();
        Ok(())
    }

    fn clear_size_caches(&mut self) {
        self.epoch = next_epoch();
        self.ascii.fill(None);
        self.cells.clear();
        self.runs.clear();
    }

    pub fn metrics(&self) -> CellMetrics {
        self.target.metrics
    }

    /// Configured families that are not installed.
    pub fn missing_families(&self) -> &[String] {
        self.library.missing()
    }

    /// Appends the glyphs of a run of cells, in column order.
    ///
    /// Cells that are next to each other may be passed together or apart. Passed together, they can
    /// form ligatures and joined scripts, and icons can see the blank after them.
    pub fn shape(&mut self, cells: &[ShapeCell<'_>], out: &mut Vec<PlacedGlyph>) {
        let epoch = self.epoch;
        let mut start = 0;
        while let Some(cell) = cells.get(start) {
            let place = |part: &Part| PlacedGlyph {
                key: GlyphKey {
                    halo: None,
                    epoch,
                    source: part.source,
                },
                column: cell.column.saturating_add(part.cell),
                offset: part.offset,
            };
            // These cells never join a script or borrow a neighboring cell. Keep all
            // the parts produced by the configured font and its OpenType features.
            if let [byte] = cell.grapheme.as_bytes()
                && byte.is_ascii_graphic()
                && cell.width == 1
                && self.config.ligatures == Ligatures::Off
            {
                let index = cell.style as usize * ASCII_COUNT + usize::from(*byte - b'!');
                let parts: &[Part] = if let Some(parts) = &self.ascii[index] {
                    parts
                } else {
                    let class = CellClass {
                        style: cell.style,
                        width: 1,
                        icon_width: 1,
                    };
                    let parts = self.shape_cell(cell.grapheme, class);
                    self.ascii[index].insert(parts.into_boxed_slice())
                };
                out.extend(parts.iter().map(place));
                start += 1;
                continue;
            }
            // Keep blanks in the input for icon_width's lookahead.
            if unicode::is_blank(cell.grapheme) {
                start += 1;
                continue;
            }
            if let Some(symbol) = unicode::single_char(cell.grapheme)
                && sprite_supported(symbol)
            {
                out.push(place(&Part {
                    source: GlyphSource::Sprite {
                        symbol,
                        width: cell.width.max(1),
                    },
                    cell: 0,
                    offset: PixelOffset::default(),
                }));
                start += 1;
                continue;
            }
            let end = self.run_end(cells, start);
            let parts = if end - start > 1 {
                self.run(&cells[start..end])
            } else {
                let class = CellClass {
                    style: cell.style,
                    width: cell.width,
                    icon_width: self.icon_width(cells, start),
                };
                self.cell(cell.grapheme, class)
            };
            out.extend(parts.iter().map(place));
            start = end;
        }
    }

    /// The pixels of a glyph. `None` when there is nothing to see, or the key is from another scale.
    pub fn rasterize(&mut self, key: GlyphKey) -> Option<GlyphImage> {
        if key.epoch != self.epoch {
            return None;
        }
        let image = match key.source {
            GlyphSource::Font { face, glyph, fit } => {
                let face = self.library.face_mut(face)?;
                self.rasterizer.draw(face, glyph, fit, self.target)
            }
            GlyphSource::Line {
                face,
                glyph,
                size,
                stretch,
            } => {
                let face = self.library.face_mut(face)?;
                self.rasterizer.draw_line(
                    face,
                    glyph,
                    f32::from_bits(size),
                    f32::from_bits(stretch),
                    self.target,
                )
            }
            GlyphSource::Sprite { symbol, width } => {
                rasterize_sprite(symbol, width, &self.target.metrics)
            }
        }?;
        match key.halo {
            None => Some(image),
            Some(width) => image
                .dilate(f64::from(width) * self.target.ppem / f64::from(self.config.size.0) / 10.0),
        }
    }

    /// Where the run starting at `start` ends: cells that are shaped together.
    fn run_end(&mut self, cells: &[ShapeCell<'_>], start: usize) -> usize {
        let first = cells[start];
        let Some(face) = self.joining_face(first) else {
            return start + 1;
        };
        let mut end = start + 1;
        while let Some(cell) = cells.get(end) {
            let previous = cells[end - 1];
            if cell.style != first.style
                || previous.column.checked_add(1) != Some(cell.column)
                || self.joining_face(*cell) != Some(face)
            {
                break;
            }
            end += 1;
        }
        end
    }

    /// The face of a cell whose glyph may depend on its neighbors.
    fn joining_face(&mut self, cell: ShapeCell<'_>) -> Option<FaceId> {
        let joins = unicode::joins(cell.grapheme);
        if (self.config.ligatures == Ligatures::Off && !joins)
            || cell.width != 1
            || unicode::is_blank(cell.grapheme)
        {
            return None;
        }
        if unicode::single_char(cell.grapheme)
            .is_some_and(|ch| sprite_supported(ch) || symbol_rule(ch).is_some())
        {
            return None;
        }
        let choice = self.choose(cell.grapheme, cell.style)?;
        (choice.paint == Paint::Outline && (joins || choice.role == Role::Primary))
            .then_some(choice.face)
    }

    fn icon_width(&self, cells: &[ShapeCell<'_>], index: usize) -> u8 {
        let cell = cells[index];
        if self.config.icons == IconSpan::OwnCells || cell.width != 1 || !is_icon(cell.grapheme) {
            return cell.width;
        }
        // Icons in a row keep to their cells, so that they align.
        let follows_icon = index.checked_sub(1).is_some_and(|previous| {
            let previous = cells[previous];
            previous.column.checked_add(1) == Some(cell.column) && is_icon(previous.grapheme)
        });
        let blank_after = cells.get(index + 1).is_some_and(|next| {
            cell.column.checked_add(1) == Some(next.column) && next.grapheme == " "
        });
        if blank_after && !follows_icon { 2 } else { 1 }
    }

    fn choose(&mut self, grapheme: &str, style: FaceStyle) -> Option<Choice> {
        let cache = self
            .choices
            .entry(style)
            .or_insert_with(|| LruCache::new(CELL_CACHE));
        if let Some(choice) = cache.get(grapheme) {
            return *choice;
        }
        let choice = self.library.choose(grapheme, style, &mut self.rasterizer);
        cache.put(grapheme.into(), choice);
        choice
    }

    /// The glyphs of a cell shaped on its own.
    fn cell(&mut self, grapheme: &str, class: CellClass) -> Rc<[Part]> {
        if let Some(parts) = self
            .cells
            .get_mut(&class)
            .and_then(|cache| cache.get(grapheme))
        {
            return Rc::clone(parts);
        }
        let parts: Rc<[Part]> = self.shape_cell(grapheme, class).into();
        self.cells
            .entry(class)
            .or_insert_with(|| LruCache::new(CELL_CACHE))
            .put(grapheme.into(), Rc::clone(&parts));
        parts
    }

    fn shape_cell(&mut self, grapheme: &str, class: CellClass) -> Vec<Part> {
        let (choice, text) = match self.choose(grapheme, class.style) {
            Some(choice) => (choice, grapheme),
            None => match self.choose("\u{FFFD}", class.style) {
                Some(choice) => (choice, "\u{FFFD}"),
                None => return Vec::new(),
            },
        };
        self.shape_text(choice, text);
        let ppem = self.ppem(choice.face);
        let part = |glyph, fit, x: f32, y: f32| Part {
            source: GlyphSource::Font {
                face: choice.face,
                glyph,
                fit,
            },
            cell: 0,
            offset: PixelOffset {
                x: pixels(x),
                y: pixels(-y),
            },
        };
        let glyphs = self.shaped.iter().filter(|glyph| glyph.glyph != 0);
        let width = class.width.max(1);
        if choice.paint == Paint::Color {
            // A sequence the font has no single picture for shows its first one.
            return glyphs
                .take(1)
                .map(|glyph| part(glyph.glyph, Fit::Emoji { width }, 0.0, 0.0))
                .collect();
        }
        if let Some(symbol) = unicode::single_char(text)
            && symbol_rule(symbol).is_some()
        {
            let width = class.icon_width.max(1);
            return glyphs
                .take(1)
                .map(|glyph| part(glyph.glyph, Fit::Icon { symbol, width }, 0.0, 0.0))
                .collect();
        }
        let advance: f32 = self.shaped.iter().map(|glyph| glyph.advance * ppem).sum();
        let cell = f32::from(u16::try_from(self.target.metrics.cell.width).unwrap_or(u16::MAX));
        let room = cell * f32::from(width);
        let natural = choice.role == Role::Primary && width == 1 && advance <= room * 1.5;
        let count = self.shaped.iter().filter(|glyph| glyph.glyph != 0).count();
        if !natural && count == 1 {
            return glyphs
                .map(|glyph| part(glyph.glyph, Fit::Cells { width }, 0.0, 0.0))
                .collect();
        }
        let (fit, shrink) = if natural || advance <= room {
            (Fit::Natural, 1.0)
        } else {
            let scale = shrink_to(room / advance);
            (Fit::Shrunk { scale }, f32::from(scale) / 255.0)
        };
        let ppem = ppem * shrink;
        let mut pen = if natural || width > 1 {
            0.0
        } else {
            ((room - advance * shrink) / 2.0).round()
        };
        let mut parts = Vec::new();
        for glyph in &self.shaped {
            if glyph.glyph != 0 {
                let x = pen + glyph.x * ppem;
                parts.push(part(glyph.glyph, fit, x, glyph.y * ppem));
            }
            pen += glyph.advance * ppem;
        }
        parts
    }

    /// The glyphs of cells shaped together. All are one cell wide and drawn by one face.
    fn run(&mut self, cells: &[ShapeCell<'_>]) -> Rc<[Part]> {
        let style = cells[0].style;
        let text: String = cells.iter().map(|cell| cell.grapheme).collect();
        if let Some(parts) = self
            .runs
            .get_mut(&style)
            .and_then(|cache| cache.get(text.as_str()))
        {
            return Rc::clone(parts);
        }
        let parts: Rc<[Part]> = self.shape_run(cells, &text).into();
        self.runs
            .entry(style)
            .or_insert_with(|| LruCache::new(RUN_CACHE))
            .put(text.into(), Rc::clone(&parts));
        parts
    }

    fn shape_run(&mut self, cells: &[ShapeCell<'_>], text: &str) -> Vec<Part> {
        let Some(choice) = self.choose(cells[0].grapheme, cells[0].style) else {
            return Vec::new();
        };
        self.shape_text(choice, text);
        let ppem = self.ppem(choice.face);
        let mut ends = Vec::with_capacity(cells.len());
        let mut end = 0;
        for cell in cells {
            end += cell.grapheme.len();
            ends.push(end);
        }
        let mut parts = Vec::with_capacity(self.shaped.len());
        let mut pen = 0.0;
        let mut cluster = None;
        for glyph in &self.shaped {
            if cluster != Some(glyph.cluster) {
                cluster = Some(glyph.cluster);
                pen = 0.0;
            }
            let cell = ends.partition_point(|end| *end <= glyph.cluster as usize);
            if glyph.glyph != 0 {
                parts.push(Part {
                    source: GlyphSource::Font {
                        face: choice.face,
                        glyph: glyph.glyph,
                        fit: Fit::Natural,
                    },
                    cell: u16::try_from(cell).unwrap_or(u16::MAX),
                    offset: PixelOffset {
                        x: pixels(pen + glyph.x * ppem),
                        y: pixels(-glyph.y * ppem),
                    },
                });
            }
            pen += glyph.advance * ppem;
        }
        parts.sort_by_key(|part| part.cell);
        parts
    }

    /// Shapes text into `self.shaped`.
    fn shape_text(&mut self, choice: Choice, text: &str) {
        self.shaped.clear();
        let Some(face) = self.library.face(choice.face) else {
            return;
        };
        let features: &[Feature] = match choice.role {
            Role::Primary => &self.features,
            Role::Fallback => &[],
        };
        self.buffer = face.shape(
            text,
            features,
            std::mem::take(&mut self.buffer),
            &mut self.shaped,
        );
    }

    #[allow(clippy::cast_possible_truncation, reason = "a font size")]
    fn ppem(&self, face: FaceId) -> f32 {
        let scale = self.library.face(face).map_or(1.0, |face| face.scale);
        (self.target.ppem * scale) as f32
    }
}

/// A number no other set of fonts in the process has had, so their keys never mix.
fn next_epoch() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn target(
    config: &FontConfig,
    scale: ScaleFactor,
    library: &mut Library,
    primary: FaceId,
) -> Result<Target, FontError> {
    let ppem = f64::from(config.size.0) * scale.0;
    if !ppem.is_finite() || !(1.0..=1000.0).contains(&ppem) {
        return Err(FontError::InvalidSize);
    }
    let face = library.face(primary).ok_or(FontError::NoFont)?;
    let height_adjustment = f64::from(config.adjust_cell_height.0) * scale.0;
    if !height_adjustment.is_finite() {
        return Err(FontError::InvalidCellHeight);
    }
    let (metrics, frame) = face.metrics.grid(ppem, config.hinting, height_adjustment);
    library.set_size(primary, ppem, frame.face_width, config.hinting);
    Ok(Target {
        metrics,
        frame,
        ppem,
        hinting: config.hinting,
    })
}

fn is_icon(grapheme: &str) -> bool {
    unicode::single_char(grapheme)
        .is_some_and(|ch| symbol_rule(ch).is_some() && !sprite_supported(ch))
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "offsets within a few cells"
)]
fn pixels(length: f32) -> i32 {
    length.round() as i32
}

/// A ratio below one in 255ths, never so small that nothing is left.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to a byte"
)]
fn shrink_to(ratio: f32) -> u8 {
    (ratio * 255.0).floor().clamp(1.0, 255.0) as u8
}
