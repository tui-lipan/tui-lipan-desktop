//! From a face's tables to whole-pixel cells.
//!
//! Follows Ghostty's `font/Metrics.zig` and `font/face/freetype.zig`, so the same font at the same
//! size gives the same grid.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "rounded pixel counts of fonts whose size is bounded"
)]

use cosmic_text::skrifa::raw::tables::os2::SelectionFlags;
use cosmic_text::skrifa::raw::{TableProvider, TableRef};
use cosmic_text::skrifa::{FontRef, MetadataProvider, instance::LocationRef, prelude::Size};

use crate::config::Hinting;
use crate::fit::Frame;
use crate::geometry::{CellMetrics, PixelSize};

/// A face's dimensions in ems, y up from the baseline.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct FaceMetrics {
    /// The widest advance in ASCII.
    advance: f64,
    ascent: f64,
    descent: f64,
    line_gap: f64,
    underline: Option<Line>,
    strikethrough: Option<Line>,
    cap_height: Option<f64>,
    x_height: Option<f64>,
    /// The height of round lowercase letters.
    overshoot: f64,
    /// The advance of 水.
    ideograph: Option<f64>,
}

/// A decoration line: the position of its top edge, and its thickness when the font gives a usable
/// one.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Line {
    position: f64,
    thickness: Option<f64>,
}

impl Line {
    /// `None` for tables that leave both values at zero.
    fn new(position: i16, thickness: i16, unit: f64) -> Option<Self> {
        if position == 0 && thickness == 0 {
            return None;
        }
        Some(Self {
            position: f64::from(position) * unit,
            thickness: (thickness > 0).then(|| f64::from(thickness) * unit),
        })
    }
}

impl FaceMetrics {
    pub(crate) fn read(font: &FontRef<'_>, location: LocationRef<'_>) -> Option<Self> {
        let units_per_em = font.head().ok()?.units_per_em();
        if units_per_em == 0 {
            return None;
        }
        let unit = 1.0 / f64::from(units_per_em);
        let (ascent, descent, line_gap) = vertical(font)?;
        let post = font.post().ok();
        let os2 = font.os2().ok();

        let charmap = font.charmap();
        let glyphs = font.glyph_metrics(Size::unscaled(), location);
        let outlines = font.outline_glyphs();
        let mut advance = 0.0_f64;
        for ch in ' '..='~' {
            let Some(glyph) = charmap.map(ch) else {
                continue;
            };
            advance = advance.max(f64::from(glyphs.advance_width(glyph).unwrap_or(0.0)));
        }
        if advance <= 0.0 {
            advance = f64::from(font.hhea().ok()?.advance_width_max().to_u16());
        }
        let height_of = |ch| {
            let bounds = crate::outline::bounds(&outlines, charmap.map(ch)?, location)?;
            Some(bounds.height * unit)
        };
        let top_of = |ch| {
            let bounds = crate::outline::bounds(&outlines, charmap.map(ch)?, location)?;
            Some((bounds.y + bounds.height) * unit)
        };
        // Those that rise above the flat ones are the round ones; the middle one speaks for them.
        let flat = top_of('x').unwrap_or(0.0);
        let mut tops: Vec<f64> = "xzroesc".chars().filter_map(top_of).collect();
        tops.sort_by(f64::total_cmp);
        tops.retain(|top| *top > flat);
        let overshoot = tops.get(tops.len() / 2).copied().unwrap_or(flat);
        let table_height = |value: Option<i16>| {
            value
                .filter(|value| *value > 0)
                .map(|value| f64::from(value) * unit)
        };
        // Patched fonts may halve the advance without touching the glyph; those values lie.
        let ideograph = charmap.map('水').and_then(|glyph| {
            let advance = f64::from(glyphs.advance_width(glyph)?);
            let width = crate::outline::bounds(&outlines, glyph, location)?.width;
            (width <= advance).then_some(advance * unit)
        });
        Some(Self {
            advance: advance * unit,
            ascent: f64::from(ascent) * unit,
            descent: f64::from(descent) * unit,
            line_gap: f64::from(line_gap) * unit,
            underline: post.and_then(|post| {
                Line::new(
                    post.underline_position().to_i16(),
                    post.underline_thickness().to_i16(),
                    unit,
                )
            }),
            strikethrough: os2.as_ref().and_then(|os2| {
                Line::new(os2.y_strikeout_position(), os2.y_strikeout_size(), unit)
            }),
            cap_height: table_height(os2.as_ref().and_then(TableRef::s_cap_height))
                .or_else(|| height_of('H')),
            x_height: table_height(os2.as_ref().and_then(TableRef::sx_height))
                .or_else(|| height_of('x')),
            overshoot,
            ideograph,
        })
    }

    fn line_height(&self) -> f64 {
        self.ascent - self.descent + self.line_gap
    }

    fn cap_height(&self) -> f64 {
        self.cap_height.unwrap_or(0.75 * self.ascent)
    }

    fn x_height(&self) -> f64 {
        self.x_height.unwrap_or(0.75 * self.cap_height())
    }

    /// The height of round lowercase letters, in pixels.
    #[allow(clippy::cast_possible_truncation, reason = "a font size")]
    pub(crate) fn overshoot(&self, ppem: f32) -> f32 {
        (self.overshoot * f64::from(ppem)) as f32
    }

    /// The width of an ideograph in ems: the font's own, or an estimate from the height of ASCII and
    /// the widths of two cells, both in pixels at `ppem`.
    ///
    /// The estimate is of hinted glyphs, as in Ghostty. At small sizes that is several percent more
    /// than the font's design, and everything from other fonts is sized by it.
    pub(crate) fn ideograph_at(&self, ppem: f64, ascii_height: Option<f64>, cell: f64) -> f64 {
        self.ideograph.unwrap_or_else(|| {
            let height = ascii_height.map_or(1.5 * self.cap_height(), |height| height / ppem);
            height.min(2.0 * cell / ppem)
        })
    }

    /// How much larger than `self` a fallback face must be drawn to look the same size as `primary`,
    /// whose ideographs are `ideograph` ems wide.
    pub(crate) fn scale_to(&self, primary: &Self, ideograph: f64, ppem: f64) -> f64 {
        let (target, own) = if let Some(own) = self.ideograph {
            (ideograph, own)
        } else if let Some(own) = self.x_height {
            (primary.x_height(), own)
        } else if let Some(own) = self.cap_height {
            (primary.cap_height(), own)
        } else {
            (primary.line_height(), self.line_height())
        };
        if own <= 0.0 || target <= 0.0 {
            return 1.0;
        }
        // Sizes are in 64ths of a pixel.
        (target / own * ppem * 64.0).round() / (ppem * 64.0)
    }

    /// The grid this face gives at `ppem` pixels per em.
    pub(crate) fn grid(
        &self,
        ppem: f64,
        hinting: Hinting,
        height_adjustment: f64,
    ) -> (CellMetrics, Frame) {
        let face_width = match hinting {
            // Light hinting keeps whole-pixel advances.
            Hinting::Light => (self.advance * ppem).round().max(1.0),
            Hinting::None => self.advance * ppem,
        };
        let face_height = self.line_height() * ppem;
        let cell_width = face_width.round().max(1.0);
        let cell_height = (face_height + height_adjustment)
            .clamp(face_height / 2.0, face_height * 2.0)
            .round()
            .max(1.0);
        // Match natural-grid rounding before adding half of any extra row height below the face.
        let natural_height = face_height.round().max(1.0);
        let face_baseline = (self.line_gap / 2.0 - self.descent) * ppem;
        let from_bottom = (face_baseline - (natural_height - face_height) / 2.0
            + (cell_height - natural_height) / 2.0)
            .round()
            .clamp(0.0, cell_height);
        let baseline = cell_height - from_bottom;

        let underline_em = self
            .underline
            .and_then(|line| line.thickness)
            .unwrap_or(0.15 * self.x_height());
        let strikethrough_em = self
            .strikethrough
            .and_then(|line| line.thickness)
            .unwrap_or(underline_em);
        let underline_top = self.underline.map_or(-underline_em, |line| line.position);
        let strikethrough_top = self
            .strikethrough
            .map_or(f64::midpoint(self.x_height(), strikethrough_em), |line| {
                line.position
            });
        let thickness = |em: f64| (em * ppem).ceil().clamp(1.0, cell_height);
        let position = |em: f64, thickness: f64| {
            (baseline - em * ppem)
                .round()
                .clamp(0.0, cell_height - thickness) as u32
        };
        let underline = thickness(underline_em);
        let strikethrough = thickness(strikethrough_em);

        let metrics = CellMetrics {
            cell: PixelSize {
                width: cell_width as u32,
                height: cell_height as u32,
            },
            baseline: baseline as u32,
            underline_position: position(underline_top, underline),
            underline_thickness: underline as u32,
            strikethrough_position: position(strikethrough_top, strikethrough),
            strikethrough_thickness: strikethrough as u32,
            box_thickness: underline as u32,
        };
        let frame = Frame {
            cell_width,
            cell_height,
            face_width,
            face_height,
            face_y: from_bottom - face_baseline,
            icon_height: (2.0 * self.cap_height() * ppem + face_height) / 3.0,
        };
        (metrics, frame)
    }
}

/// Ascent, descent and line gap in font units, from the table the font means to be used.
fn vertical(font: &FontRef<'_>) -> Option<(i16, i16, i16)> {
    let hhea = font.hhea().ok().map(|hhea| {
        (
            hhea.ascender().to_i16(),
            hhea.descender().to_i16(),
            hhea.line_gap().to_i16(),
        )
    });
    let Ok(os2) = font.os2() else {
        return hhea;
    };
    let typo = (
        os2.s_typo_ascender(),
        os2.s_typo_descender(),
        os2.s_typo_line_gap(),
    );
    if os2
        .fs_selection()
        .contains(SelectionFlags::USE_TYPO_METRICS)
    {
        return Some(typo);
    }
    let usable = |(ascent, descent, _): &(i16, i16, i16)| *ascent != 0 || *descent != 0;
    hhea.filter(usable)
        .or(Some(typo).filter(usable))
        .or_else(|| {
            Some((
                i16::try_from(os2.us_win_ascent()).ok()?,
                i16::try_from(os2.us_win_descent()).ok()?.checked_neg()?,
                0,
            ))
        })
}
