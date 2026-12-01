//! Finding the face that draws a grapheme.

use std::collections::HashMap;

use cosmic_text::fontdb::{Database, Family, ID, Query, Source, Stretch, Style, Weight};
use cosmic_text::harfrust::UnicodeBuffer;
use cosmic_text::{Fallback, FontSystem, PlatformFallback};
use std::sync::Arc;

use crate::config::{FontConfig, FontError, FontVariation, Hinting};
use crate::coverage::Coverage;
use crate::discovery;
use crate::face::{Face, ShapedGlyph};
use crate::glyph::{FaceId, FaceStyle};
use crate::metrics::FaceMetrics;
use crate::raster::Rasterizer;
use crate::unicode::{self, Presentation};

/// How many font faces may be loaded. More than any text needs; [`FaceId`] counts them in 16 bits.
const MAX_FACES: usize = 1024;

/// What draws a grapheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Choice {
    pub(crate) face: FaceId,
    pub(crate) role: Role,
    pub(crate) paint: Paint,
}

/// Whether a face sets the grid or fills in for what that one lacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    Primary,
    Fallback,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Paint {
    Outline,
    Color,
}

/// Every available font, and the faces loaded so far.
pub(crate) struct Library {
    system: FontSystem,
    /// Families to try first: the configured ones, then the system's monospace ones. All installed.
    families: Vec<String>,
    /// How many of `families` the configuration named.
    configured: usize,
    missing: Vec<String>,
    /// Families by script and for symbols and emoji, if the system has any.
    platform: Platform,
    variations: Vec<FontVariation>,
    faces: Vec<Face>,
    loaded: HashMap<(ID, FaceStyle), Option<FaceId>>,
    size: Option<Size>,
    coverage: Option<Coverage>,
    buffer: UnicodeBuffer,
    shaped: Vec<ShapedGlyph>,
}

/// What fallback faces are sized by.
struct Size {
    primary: FaceMetrics,
    /// The width of an ideograph beside the primary face, in ems.
    ideograph: f64,
    ppem: f64,
}

/// Whether the platform's own fallback families apply.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Platform {
    System,
    /// Only the given fonts, so results do not depend on the machine.
    Given,
}

impl Library {
    /// Uses the fonts installed on the system.
    pub(crate) fn system(config: &FontConfig) -> Result<Self, FontError> {
        Self::new(
            config,
            discovery::system_database(),
            &discovery::monospace_families(),
            Platform::System,
        )
    }

    /// Uses the given font files only.
    pub(crate) fn given(
        config: &FontConfig,
        fonts: impl IntoIterator<Item = Vec<u8>>,
    ) -> Result<Self, FontError> {
        let mut database = Database::new();
        for font in fonts {
            database.load_font_source(Source::Binary(Arc::new(font)));
        }
        Self::new(config, database, &[], Platform::Given)
    }

    fn new(
        config: &FontConfig,
        database: Database,
        defaults: &[String],
        platform: Platform,
    ) -> Result<Self, FontError> {
        let locale = match platform {
            Platform::System => sys_locale::get_locale(),
            Platform::Given => None,
        };
        let locale = locale.unwrap_or_else(|| "en-US".to_string());
        let mut families = Vec::new();
        let mut missing = Vec::new();
        for family in &config.families {
            match installed(&database, family) {
                Some(family) if families.contains(&family) => {}
                Some(family) => families.push(family),
                None => missing.push(family.clone()),
            }
        }
        let configured = families.len();
        for family in defaults
            .iter()
            .filter_map(|name| installed(&database, name))
        {
            if !families.contains(&family) {
                families.push(family);
            }
        }
        let any = || {
            let face = database
                .faces()
                .find(|face| face.monospaced)
                .or_else(|| database.faces().next())?;
            Some(face.families.first()?.0.clone())
        };
        if families.is_empty() {
            families.push(any().ok_or(FontError::NoFont)?);
        }
        Ok(Self {
            system: FontSystem::new_with_locale_and_db(locale, database),
            families,
            configured,
            missing,
            platform,
            variations: config.variations.clone(),
            faces: Vec::new(),
            loaded: HashMap::new(),
            size: None,
            coverage: None,
            buffer: UnicodeBuffer::new(),
            shaped: Vec::new(),
        })
    }

    /// Configured families that are not installed.
    pub(crate) fn missing(&self) -> &[String] {
        &self.missing
    }

    pub(crate) fn face(&self, id: FaceId) -> Option<&Face> {
        self.faces.get(usize::from(id.0))
    }

    pub(crate) fn face_mut(&mut self, id: FaceId) -> Option<&mut Face> {
        self.faces.get_mut(usize::from(id.0))
    }

    /// Loads the face that sets the grid, dropping families that turn out to be unusable.
    pub(crate) fn primary(&mut self) -> Result<FaceId, FontError> {
        while let Some(family) = self.families.first().cloned() {
            if let Some(face) = self.in_family(&family, FaceStyle::Regular) {
                return Ok(face);
            }
            self.families.remove(0);
            self.configured = self.configured.saturating_sub(1);
        }
        Err(FontError::NoFont)
    }

    /// The face that draws a grapheme, if any font has it.
    pub(crate) fn choose(
        &mut self,
        grapheme: &str,
        style: FaceStyle,
        rasterizer: &mut Rasterizer,
    ) -> Option<Choice> {
        let wanted = match Presentation::of(grapheme) {
            Presentation::Text => Paint::Outline,
            Presentation::Emoji => Paint::Color,
        };
        let mut second_best = None;
        let families = self.candidates(grapheme, wanted);
        for (index, family) in families.iter().enumerate() {
            let Some(face) = self.in_family(family, style) else {
                continue;
            };
            let Some(paint) = self.draws(face, grapheme, rasterizer) else {
                continue;
            };
            let choice = Choice {
                face,
                role: if Some(family) == self.families.first() && index < self.families.len() {
                    Role::Primary
                } else {
                    Role::Fallback
                },
                paint,
            };
            if paint == wanted {
                return Some(choice);
            }
            second_best.get_or_insert(choice);
        }

        let base = grapheme.chars().next()?;
        if self.coverage.is_none() {
            self.coverage = Some(Coverage::read(self.system.db()));
        }
        let covered: Vec<ID> = self.coverage.as_ref()?.faces(base).collect();
        for id in covered {
            let Some(family) = self.family_of(id) else {
                continue;
            };
            let Some(face) = self.in_family(&family, style) else {
                continue;
            };
            let Some(paint) = self.draws(face, grapheme, rasterizer) else {
                continue;
            };
            let choice = Choice {
                face,
                role: Role::Fallback,
                paint,
            };
            if paint == wanted {
                return Some(choice);
            }
            second_best.get_or_insert(choice);
        }
        // Better the base without its marks than nothing.
        second_best.or_else(|| {
            let mut chars = grapheme.chars();
            chars.next();
            chars.next()?;
            let base = &grapheme[..grapheme.len() - chars_len(grapheme)];
            self.choose(base, style, rasterizer)
        })
    }

    /// Families to try in order.
    fn candidates(&self, grapheme: &str, wanted: Paint) -> Vec<String> {
        let mut candidates = self.families.clone();
        if self.platform == Platform::Given {
            return candidates;
        }
        let mut add = |family: &str| candidates.push(family.to_string());
        if wanted == Paint::Color {
            discovery::EMOJI_FAMILIES.iter().copied().for_each(&mut add);
        }
        let script = unicode::script(grapheme);
        let locale = self.system.locale();
        let language = locale.split(['-', '_']).next().unwrap_or(locale);
        for name in [locale, language] {
            PlatformFallback
                .script_fallback(script, name)
                .iter()
                .copied()
                .for_each(&mut add);
        }
        PlatformFallback
            .common_fallback()
            .iter()
            .copied()
            .for_each(&mut add);
        candidates
    }

    /// How a face would draw a grapheme, or `None` when it lacks part of it.
    fn draws(&mut self, id: FaceId, grapheme: &str, rasterizer: &mut Rasterizer) -> Option<Paint> {
        let face = self.faces.get(usize::from(id.0))?;
        let base = face.glyph(grapheme.chars().next()?)?;
        let glyph = if grapheme.chars().nth(1).is_none() {
            base.to_u32()
        } else {
            self.shaped.clear();
            self.buffer = face.shape(
                grapheme,
                &[],
                std::mem::take(&mut self.buffer),
                &mut self.shaped,
            );
            if self.shaped.iter().any(|glyph| glyph.glyph == 0) {
                return None;
            }
            self.shaped.first()?.glyph
        };
        if rasterizer.has_color(face, glyph) {
            Some(Paint::Color)
        } else {
            face.has_outline(glyph.into()).then_some(Paint::Outline)
        }
    }

    /// The face of a family nearest to a style.
    pub(crate) fn in_family(&mut self, family: &str, style: FaceStyle) -> Option<FaceId> {
        let query = Query {
            families: &[Family::Name(family)],
            weight: if style.is_bold() {
                Weight::BOLD
            } else {
                Weight::NORMAL
            },
            stretch: Stretch::Normal,
            style: if style.is_italic() {
                Style::Italic
            } else {
                Style::Normal
            },
        };
        let id = self.system.db().query(&query)?;
        if let Some(face) = self.loaded.get(&(id, style)) {
            return *face;
        }
        let configured = self.families[..self.configured]
            .iter()
            .any(|name| name == family);
        let variations: &[FontVariation] = if configured { &self.variations } else { &[] };
        let face = (self.faces.len() < MAX_FACES)
            .then(|| Face::load(&mut self.system, id, style, variations))
            .flatten()
            .and_then(|mut face| {
                let index = u16::try_from(self.faces.len()).ok()?;
                face.fallback = self.families.first().is_none_or(|first| first != family);
                self.faces.push(face);
                self.size_fallback(usize::from(index));
                Some(FaceId(index))
            });
        self.loaded.insert((id, style), face);
        face
    }

    /// Sizes every fallback face for a primary face of `ppem` pixels per em and cells `cell` pixels
    /// wide.
    pub(crate) fn set_size(&mut self, primary: FaceId, ppem: f64, cell: f64, hinting: Hinting) {
        let Some(face) = self.face_mut(primary) else {
            return;
        };
        #[allow(clippy::cast_possible_truncation, reason = "a font size")]
        let ascii_height = face.ascii_height(ppem as f32, hinting);
        self.size = Some(Size {
            primary: face.metrics,
            ideograph: face.metrics.ideograph_at(ppem, ascii_height, cell),
            ppem,
        });
        for index in 0..self.faces.len() {
            self.size_fallback(index);
        }
    }

    fn size_fallback(&mut self, index: usize) {
        if let (Some(size), Some(face)) = (&self.size, self.faces.get_mut(index))
            && face.fallback
        {
            face.scale = face
                .metrics
                .scale_to(&size.primary, size.ideograph, size.ppem);
        }
    }

    fn family_of(&self, id: ID) -> Option<String> {
        Some(self.system.db().face(id)?.families.first()?.0.clone())
    }
}

/// The installed spelling of a family's name.
fn installed(database: &Database, family: &str) -> Option<String> {
    database
        .faces()
        .flat_map(|face| &face.families)
        .find(|(name, _)| name.eq_ignore_ascii_case(family))
        .map(|(name, _)| name.clone())
}

/// The length of everything after the first character.
fn chars_len(grapheme: &str) -> usize {
    grapheme.chars().skip(1).map(char::len_utf8).sum()
}
