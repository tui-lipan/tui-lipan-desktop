//! Finding the face that draws a grapheme.

use std::collections::HashMap;

use cosmic_text::fontdb::{Database, Family, ID, Query, Source, Stretch, Style, Weight};
use cosmic_text::harfrust::UnicodeBuffer;
use cosmic_text::{Fallback, FontSystem, PlatformFallback};
use std::sync::Arc;

use crate::config::{FontConfig, FontError, FontVariation, Hinting};
use crate::coverage::{Coverage, Part};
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
    /// Families to try first: the configured ones, or the one that stands in for them. All installed.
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
    /// The families the system tries, once asked.
    order: Option<Vec<String>>,
    coverage: Option<Coverage>,
    buffer: UnicodeBuffer,
    shaped: Vec<ShapedGlyph>,
}

/// A search for a face that draws a grapheme.
struct Search<'a> {
    grapheme: &'a str,
    style: FaceStyle,
    wanted: Paint,
    /// The first face that draws it, but not as wanted.
    second_best: Option<Choice>,
    rasterizer: &'a mut Rasterizer,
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
    pub(crate) fn system(config: &FontConfig, database: Database) -> Self {
        Self::new(config, database, Platform::System)
    }

    /// Reuse font discovery when creating a separate window's fonts.
    pub(crate) fn reconfigured(&self, config: &FontConfig) -> Self {
        Self::new(config, self.system.db().clone(), self.platform)
    }

    /// Uses the given font files only.
    pub(crate) fn given(config: &FontConfig, fonts: impl IntoIterator<Item = Vec<u8>>) -> Self {
        let mut database = Database::new();
        for font in fonts {
            database.load_font_source(Source::Binary(Arc::new(font)));
        }
        Self::new(config, database, Platform::Given)
    }

    fn new(config: &FontConfig, database: Database, platform: Platform) -> Self {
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
        // fontdb's generic sans can name an uninstalled family, particularly on Linux.
        // Prefer a known proportional UI font over fallback to an arbitrary first face.
        let mut database = database;
        if database
            .query(&Query {
                families: &[Family::SansSerif],
                ..Query::default()
            })
            .is_none()
            && let Some(sans) = [
                "Segoe UI",
                "Helvetica Neue",
                "Noto Sans",
                "DejaVu Sans",
                "Liberation Sans",
            ]
            .iter()
            .find_map(|name| installed(&database, name))
        {
            database.set_sans_serif_family(sans);
        }
        Self {
            system: FontSystem::new_with_locale_and_db(locale, database),
            families,
            configured,
            missing,
            platform,
            variations: config.variations.clone(),
            faces: Vec::new(),
            loaded: HashMap::new(),
            size: None,
            order: None,
            coverage: None,
            buffer: UnicodeBuffer::new(),
            shaped: Vec::new(),
        }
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

    /// Loads the face that sets the grid: of the first usable configured family, or else of the
    /// system's monospace font.
    pub(crate) fn primary(&mut self) -> Result<FaceId, FontError> {
        while let Some(family) = self.families.first().cloned() {
            if let Some(face) = self.in_family(&family, FaceStyle::Regular) {
                return Ok(face);
            }
            self.families.remove(0);
            self.configured = self.configured.saturating_sub(1);
        }
        for family in self.default_families() {
            if let Some(face) = self.in_family(&family, FaceStyle::Regular) {
                self.families.push(family);
                return Ok(face);
            }
        }
        Err(FontError::NoFont)
    }

    /// Installed families to use when none is configured, best first.
    fn default_families(&mut self) -> Vec<String> {
        let mut names = match self.platform {
            Platform::System => self.order().to_vec(),
            Platform::Given => Vec::new(),
        };
        names.extend(
            discovery::MONOSPACE_FAMILIES
                .iter()
                .map(ToString::to_string),
        );
        let database = self.system.db();
        let mut families: Vec<String> = names
            .iter()
            .filter_map(|name| installed(database, name))
            .collect();
        let mut faces: Vec<_> = database.faces().collect();
        faces.sort_by_key(|face| !face.monospaced);
        let any = faces.iter().filter_map(|face| face.families.first());
        families.extend(any.map(|(name, _)| name.clone()));
        families
    }

    /// The families the system tries. Asked once, and only when needed.
    fn order(&mut self) -> &[String] {
        let platform = self.platform;
        self.order.get_or_insert_with(|| match platform {
            Platform::System => discovery::system_order(),
            Platform::Given => Vec::new(),
        })
    }

    /// The face that draws a grapheme, if any font has it.
    ///
    /// The user's families come first, then the system's order, then families known to be good on
    /// the platform, then any that has it.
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
        let mut search = Search {
            grapheme,
            style,
            wanted,
            second_best: None,
            rasterizer,
        };
        let found = self
            .search_families(&self.families.clone(), &mut search)
            .or_else(|| self.search_coverage(Part::Ordered, &mut search))
            .or_else(|| {
                self.search_families(&self.platform_families(grapheme, wanted), &mut search)
            })
            .or_else(|| self.search_coverage(Part::Others, &mut search))
            .or(search.second_best);
        // Better the base without its marks than nothing.
        found.or_else(|| {
            let base = &grapheme[..grapheme.len() - chars_len(grapheme)];
            (base.len() < grapheme.len())
                .then(|| self.choose(base, style, rasterizer))
                .flatten()
        })
    }

    fn search_families(&mut self, families: &[String], search: &mut Search<'_>) -> Option<Choice> {
        families
            .iter()
            .find_map(|family| self.consider(family, search))
    }

    fn search_coverage(&mut self, part: Part, search: &mut Search<'_>) -> Option<Choice> {
        let base = search.grapheme.chars().next()?;
        if self.coverage.is_none() {
            let order = self.order().to_vec();
            self.coverage = Some(Coverage::new(self.system.db(), &order));
        }
        let mut skip = 0;
        while let Some((id, next)) =
            self.coverage
                .as_ref()?
                .next(self.system.db(), part, base, skip)
        {
            skip = next;
            let choice = self
                .family_of(id)
                .and_then(|family| self.consider(&family, search));
            if choice.is_some() {
                return choice;
            }
        }
        None
    }

    /// Whether a family draws the grapheme as wanted. Notes it when it does so otherwise.
    fn consider(&mut self, family: &str, search: &mut Search<'_>) -> Option<Choice> {
        let face = self.in_family(family, search.style)?;
        let paint = self.draws(face, search.grapheme, search.rasterizer)?;
        let primary = self.families.first().is_some_and(|first| first == family);
        let choice = Choice {
            face,
            role: if primary {
                Role::Primary
            } else {
                Role::Fallback
            },
            paint,
        };
        if paint == search.wanted {
            return Some(choice);
        }
        search.second_best.get_or_insert(choice);
        None
    }

    /// Families known to have a script, symbols or emoji on the platform, best first.
    fn platform_families(&self, grapheme: &str, wanted: Paint) -> Vec<String> {
        if self.platform == Platform::Given {
            return Vec::new();
        }
        let mut families = discovery::MONOSPACE_FAMILIES.to_vec();
        if wanted == Paint::Color {
            families.extend(discovery::EMOJI_FAMILIES);
        }
        let script = unicode::script(grapheme);
        let locale = self.system.locale();
        let language = locale.split(['-', '_']).next().unwrap_or(locale);
        for name in [locale, language] {
            families.extend(PlatformFallback.script_fallback(script, name));
        }
        families.extend(PlatformFallback.common_fallback());
        families.into_iter().map(str::to_string).collect()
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
        self.by_id(id, style)
    }

    pub(crate) fn shape_line(
        &mut self,
        spans: &[crate::LineSpan<'_>],
        size: f32,
        height: f32,
    ) -> cosmic_text::Buffer {
        use cosmic_text::{Align, Attrs, Buffer, Metrics, Shaping, Wrap};
        let mut buffer = Buffer::new_empty(Metrics::new(size, height));
        buffer.set_wrap(Wrap::None);
        let mono = self
            .families
            .first()
            .map_or(Family::Monospace, |name| Family::Name(name));
        let attrs = Attrs::new();
        let runs = spans.iter().enumerate().map(|(i, s)| {
            let attrs = Attrs::new()
                .metadata(i)
                .family(if s.monospace { mono } else { Family::SansSerif })
                .weight(if s.style.is_bold() {
                    Weight::BOLD
                } else {
                    Weight::NORMAL
                })
                .style(if s.style.is_italic() {
                    Style::Italic
                } else {
                    Style::Normal
                });
            (s.text, attrs)
        });
        buffer.set_rich_text(runs, &attrs, Shaping::Advanced, Some(Align::Left));
        buffer.shape_until_scroll(&mut self.system, false);
        buffer
    }

    pub(crate) fn by_id(&mut self, id: ID, style: FaceStyle) -> Option<FaceId> {
        if let Some(face) = self.loaded.get(&(id, style)) {
            return *face;
        }
        let family = self.family_of(id)?;
        let configured = self.families[..self.configured].contains(&family);
        let variations: &[FontVariation] = if configured { &self.variations } else { &[] };
        let face = (self.faces.len() < MAX_FACES)
            .then(|| Face::load(&mut self.system, id, style, variations))
            .flatten()
            .and_then(|mut face| {
                let index = u16::try_from(self.faces.len()).ok()?;
                face.fallback = self.families.first().is_none_or(|first| first != &family);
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
