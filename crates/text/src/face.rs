//! A loaded font face: shaping, hinting and what it can draw.

use std::collections::HashMap;
use std::sync::Arc;

use cosmic_text::harfrust::{Feature, ShaperData, ShaperInstance, UnicodeBuffer};
use cosmic_text::skrifa::instance::{Location, LocationRef};
use cosmic_text::skrifa::outline::{
    DrawSettings, Engine, GlyphStyles, HintingInstance, HintingOptions, OutlineGlyphFormat,
    SmoothMode, Target,
};
use cosmic_text::skrifa::raw::TableProvider;
use cosmic_text::skrifa::{FontRef, GlyphId, MetadataProvider, Tag, prelude::Size};
use cosmic_text::{Font, FontSystem, fontdb};

use crate::accents::{self, Marks, VerticalFit};
use crate::config::{FontVariation, Hinting};
use crate::glyph::FaceStyle;
use crate::metrics::FaceMetrics;
use crate::outline::{self, Outline};

/// What a face lacks and drawing makes up for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Synthesis {
    pub(crate) bold: bool,
    pub(crate) italic: bool,
}

/// A glyph of a shaped run. Lengths are in ems.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ShapedGlyph {
    pub(crate) glyph: u32,
    /// The byte offset of the glyph's cluster in the text.
    pub(crate) cluster: u32,
    pub(crate) advance: f32,
    pub(crate) x: f32,
    pub(crate) y: f32,
}

pub(crate) struct Face {
    font: Arc<Font>,
    index: u32,
    location: Location,
    shaper: ShaperData,
    instance: ShaperInstance,
    styles: Option<GlyphStyles>,
    hinter: Option<Hinter>,
    marks: HashMap<u32, Marks>,
    /// Glyphs fitted like another one, their bare letter.
    letters: HashMap<u32, u32>,
    units_per_em: f32,
    pub(crate) metrics: FaceMetrics,
    pub(crate) synthesis: Synthesis,
    /// Has color glyphs, as layers or bitmaps.
    pub(crate) color: bool,
    /// The size relative to the primary face.
    pub(crate) scale: f64,
}

struct Hinter {
    ppem: f32,
    instance: HintingInstance,
}

impl Face {
    /// Loads a face of the database, set to the weight and slant of `style` as far as its axes go.
    pub(crate) fn load(
        system: &mut FontSystem,
        id: fontdb::ID,
        style: FaceStyle,
        variations: &[FontVariation],
    ) -> Option<Self> {
        let info = system.db().face(id)?;
        let (index, weight, slant) = (info.index, info.weight, info.style);
        let font = system.get_font(id, weight)?;
        let font_ref = FontRef::from_index(font.data(), index).ok()?;

        let axes = font_ref.axes();
        let has_axis = |tag: &[u8; 4]| axes.get_by_tag(Tag::new(tag)).is_some();
        let mut settings = Vec::new();
        if has_axis(b"wght") {
            let weight = if style.is_bold() { 700.0 } else { 400.0 };
            settings.push((Tag::new(b"wght"), weight));
        }
        if style.is_italic() {
            if has_axis(b"ital") {
                settings.push((Tag::new(b"ital"), 1.0));
            } else if let Some(axis) = axes.get_by_tag(Tag::new(b"slnt")) {
                settings.push((axis.tag(), axis.min_value()));
            }
        }
        for variation in variations {
            // Bold keeps its weight when the user tunes the regular one.
            if !(style.is_bold() && variation.axis == *b"wght") {
                settings.push((Tag::new(&variation.axis), variation.value));
            }
        }
        let synthesis = Synthesis {
            bold: style.is_bold() && weight < fontdb::Weight::SEMIBOLD && !has_axis(b"wght"),
            italic: style.is_italic()
                && slant == fontdb::Style::Normal
                && !has_axis(b"ital")
                && !has_axis(b"slnt"),
        };
        let location = axes.location(settings.iter().copied());
        let has_table = |tag: &[u8; 4]| font_ref.table_data(Tag::new(tag)).is_some();
        let color = (has_table(b"COLR") && has_table(b"CPAL"))
            || (has_table(b"CBDT") && has_table(b"CBLC"))
            || has_table(b"sbix");
        let outlines = font_ref.outline_glyphs();
        outlines
            .format()
            .is_some()
            .then_some(())
            .or(color.then_some(()))?;
        let styles = matches!(outlines.format(), Some(OutlineGlyphFormat::Glyf))
            .then(|| GlyphStyles::new(&outlines));

        Some(Self {
            index,
            shaper: ShaperData::new(&font_ref),
            instance: ShaperInstance::from_coords(&font_ref, location.coords().iter().copied()),
            styles,
            hinter: None,
            marks: accents::by_glyph(&font_ref),
            letters: accents::letters_by_glyph(&font_ref),
            units_per_em: f32::from(font_ref.head().ok()?.units_per_em()),
            metrics: FaceMetrics::read(&font_ref, LocationRef::from(&location))?,
            location,
            synthesis,
            color,
            scale: 1.0,
            font,
        })
    }

    fn font_ref(&self) -> Option<FontRef<'_>> {
        FontRef::from_index(self.font.data(), self.index).ok()
    }

    pub(crate) fn as_swash(&self) -> swash::FontRef<'_> {
        self.font.as_swash()
    }

    pub(crate) fn glyph(&self, ch: char) -> Option<GlyphId> {
        self.font_ref()?
            .charmap()
            .map(ch)
            .filter(|glyph| glyph.to_u32() != 0)
    }

    /// Whether a glyph's outline has anything to draw.
    pub(crate) fn has_outline(&self, glyph: GlyphId) -> bool {
        self.font_ref().is_some_and(|font| {
            outline::bounds(
                &font.outline_glyphs(),
                glyph,
                LocationRef::from(&self.location),
            )
            .is_some()
        })
    }

    /// The advance of a glyph in ems.
    pub(crate) fn advance(&self, glyph: u32) -> Option<f64> {
        let font = self.font_ref()?;
        let advance = font
            .glyph_metrics(Size::unscaled(), LocationRef::from(&self.location))
            .advance_width(GlyphId::new(glyph))?;
        Some(f64::from(advance / self.units_per_em))
    }

    /// Shapes text left to right. `buffer` is returned for reuse.
    pub(crate) fn shape(
        &self,
        text: &str,
        features: &[Feature],
        mut buffer: UnicodeBuffer,
        out: &mut Vec<ShapedGlyph>,
    ) -> UnicodeBuffer {
        let Some(font) = self.font_ref() else {
            return buffer;
        };
        buffer.push_str(text);
        buffer.guess_segment_properties();
        // Cells are laid out left to right whatever the script.
        buffer.set_direction(cosmic_text::harfrust::Direction::LeftToRight);
        let shaper = self
            .shaper
            .shaper(&font)
            .instance(Some(&self.instance))
            .build();
        let glyphs = shaper.shape(buffer, features);
        let ems = |units: i32| to_ems(units, self.units_per_em);
        out.extend(
            glyphs
                .glyph_infos()
                .iter()
                .zip(glyphs.glyph_positions())
                .map(|(info, position)| ShapedGlyph {
                    glyph: info.glyph_id,
                    cluster: info.cluster,
                    advance: ems(position.x_advance),
                    x: ems(position.x_offset),
                    y: ems(position.y_offset),
                }),
        );
        glyphs.clear()
    }

    /// The outline of a glyph, fitted to the pixel grid when `hinting` says so.
    pub(crate) fn outline(&mut self, glyph: u32, ppem: f32, hinting: Hinting) -> Option<Outline> {
        let font = FontRef::from_index(self.font.data(), self.index).ok()?;
        let outlines = font.outline_glyphs();
        let glyph = GlyphId::new(glyph);
        let location = LocationRef::from(&self.location);
        if hinting == Hinting::Light {
            if self
                .hinter
                .as_ref()
                .is_none_or(|hinter| hinter.ppem.to_bits() != ppem.to_bits())
            {
                // What FreeType does for light hinting: CFF has its own vertical-only hinter,
                // everything else goes through the autohinter.
                let engine = match &self.styles {
                    Some(styles) if !outlines.require_interpreter() => {
                        Engine::Auto(Some(styles.clone()))
                    }
                    _ => Engine::Interpreter,
                };
                let options = HintingOptions {
                    engine,
                    target: Target::from(SmoothMode::Light),
                };
                self.hinter = HintingInstance::new(&outlines, Size::new(ppem), location, options)
                    .ok()
                    .map(|instance| Hinter { ppem, instance });
            }
            if let Some(hinter) = &self.hinter {
                let settings = || DrawSettings::hinted(&hinter.instance, false);
                let letter = self.letters.get(&glyph.to_u32()).copied().map(GlyphId::new);
                let fitted = letter.filter(|_| self.styles.is_some()).and_then(|letter| {
                    let plain = || DrawSettings::unhinted(Size::new(ppem), location);
                    let mut hinted = Outline::draw(&outlines, letter, settings())?;
                    let mut bare = Outline::draw(&outlines, letter, plain())?;
                    let mut outline = Outline::draw(&outlines, glyph, plain())?;
                    VerticalFit::measure(&mut bare, &mut hinted)?.apply(&mut outline);
                    Some(outline)
                });
                let outline = fitted.or_else(|| Outline::draw(&outlines, glyph, settings()));
                if let Some(mut outline) = outline {
                    if self.styles.is_some()
                        && let Some(marks) = self.marks.get(&glyph.to_u32())
                    {
                        marks.separate(&mut outline, self.metrics.hinted_x_height(ppem));
                    }
                    return Some(outline);
                }
            }
        }
        Outline::draw(
            &outlines,
            glyph,
            DrawSettings::unhinted(Size::new(ppem), location),
        )
    }
}

#[allow(clippy::cast_precision_loss, reason = "font units fit f32 exactly")]
fn to_ems(units: i32, units_per_em: f32) -> f32 {
    units as f32 / units_per_em
}

impl FaceStyle {
    pub(crate) fn is_bold(self) -> bool {
        matches!(self, Self::Bold | Self::BoldItalic)
    }

    pub(crate) fn is_italic(self) -> bool {
        matches!(self, Self::Italic | Self::BoldItalic)
    }
}
