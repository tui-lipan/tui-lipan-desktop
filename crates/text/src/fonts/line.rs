//! Single-line shaping for physical-pixel text. Keep the visual cluster positions alongside
//! the ink so callers can map a pointer back through ligatures, fallback and bidirectional text.
use super::{FaceStyle, Fonts, GlyphKey, GlyphSource};
use std::ops::Range;

/// A style span. Byte offsets in the output address the concatenation of all these spans.
#[derive(Clone, Copy, Debug)]
pub struct LineSpan<'a> {
    pub text: &'a str,
    pub style: FaceStyle,
    pub monospace: bool,
}

/// A glyph positioned from the top left of the line.
#[derive(Debug)]
pub struct LineGlyph {
    pub key: GlyphKey,
    pub span: usize,
    pub x: f32,
    pub y: f32,
    pub cluster: Range<usize>,
    pub advance: Range<f32>,
    pub rtl: bool,
}

/// Natural width text, compressed only if it would otherwise overflow its allocation.
#[derive(Debug, Default)]
pub struct ShapedLine {
    pub glyphs: Vec<LineGlyph>,
    pub width: f32,
}

impl Fonts {
    /// Measure the uncompressed advance without resolving glyph keys for rasterization.
    pub fn measure_line(&mut self, spans: &[LineSpan<'_>], size: f32, height: f32) -> Option<f32> {
        if !(1.0..=512.0).contains(&size) || !height.is_finite() || height <= 0.0 {
            return None;
        }
        let buffer = self.library.shape_line(spans, size, height);
        let mut lines = buffer.layout_runs();
        let width = lines.next()?.line_w;
        lines.next().is_none().then_some(width)
    }

    /// Shape one line within a box of physical pixels. Position each face on a common baseline.
    pub fn shape_line(
        &mut self,
        spans: &[LineSpan<'_>],
        size: f32,
        width: f32,
        height: f32,
    ) -> ShapedLine {
        if !(1.0..=512.0).contains(&size)
            || !width.is_finite()
            || !height.is_finite()
            || width <= 0.0
            || height <= 0.0
        {
            return ShapedLine::default();
        }
        let buffer = self.library.shape_line(spans, size, height);
        let Some(run) = buffer.layout_runs().next() else {
            return ShapedLine::default();
        };
        let stretch = if run.line_w > width {
            width / run.line_w
        } else {
            1.0
        };
        let mut glyphs = Vec::with_capacity(run.glyphs.len());
        for g in run.glyphs {
            let Some(span) = spans.get(g.metadata) else {
                continue;
            };
            let Some(face) = self.library.by_id(g.font_id, span.style) else {
                continue;
            };
            glyphs.push(LineGlyph {
                key: GlyphKey {
                    halo: None,
                    epoch: self.epoch,
                    source: GlyphSource::Line {
                        face,
                        glyph: g.glyph_id,
                        size: g.font_size.to_bits(),
                        stretch: stretch.to_bits(),
                    },
                },
                span: g.metadata,
                x: (g.x + g.x_offset * g.font_size) * stretch,
                y: run.line_y + g.y - g.y_offset * g.font_size,
                cluster: g.start..g.end,
                advance: g.x * stretch..(g.x + g.w) * stretch,
                rtl: g.level.is_rtl(),
            });
        }
        ShapedLine {
            glyphs,
            width: run.line_w * stretch,
        }
    }
}
