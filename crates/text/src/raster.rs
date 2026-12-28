//! Drawing glyphs into coverage masks and color images.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "pixel sizes of single glyphs"
)]

use swash::scale::{Render, ScaleContext, Source, StrikeWith, image::Image};
use swash::zeno::{Mask, Origin, Scratch, Stroke};

use crate::config::Hinting;
use crate::face::Face;
use crate::fit::{Frame, Ink, Rule, symbol_rule};
use crate::geometry::{CellMetrics, PixelOffset, PixelSize};
use crate::glyph::{Fit, GlyphFormat, GlyphImage};
use crate::outline::Outline;

/// The slant of a synthesized italic: the tangent of 12 degrees.
const ITALIC_SKEW: f32 = 0.212_556_56;
/// How far a glyph from another font may reach out of its cells before it is shrunk.
const OVERHANG: f64 = 1.0;

/// What a glyph is drawn for.
#[derive(Clone, Copy)]
pub(crate) struct Target {
    pub(crate) metrics: CellMetrics,
    pub(crate) frame: Frame,
    /// Pixels per em of the primary face.
    pub(crate) ppem: f64,
    pub(crate) hinting: Hinting,
}

impl Target {
    fn ppem_of(&self, face: &Face) -> f32 {
        (self.ppem * face.scale) as f32
    }

    /// From the bottom of the cell to the baseline.
    fn baseline(&self) -> f64 {
        f64::from(self.metrics.cell.height) - f64::from(self.metrics.baseline)
    }
}

#[derive(Default)]
pub(crate) struct Rasterizer {
    scaler: ScaleContext,
    scratch: Scratch,
}

impl Rasterizer {
    /// Draws a glyph, or returns `None` when there is nothing to see.
    pub(crate) fn draw(
        &mut self,
        face: &mut Face,
        glyph: u32,
        fit: Fit,
        target: Target,
    ) -> Option<GlyphImage> {
        if face.color
            && let Some(image) = self.color(face, glyph, fit, target)
        {
            return Some(image);
        }
        let mut outline = fitted(face, glyph, fit, target)?;
        if face.synthesis.italic {
            outline.skew(ITALIC_SKEW);
        }
        let bold = face.synthesis.bold.then(|| bold_stroke(face, target));
        self.mask(&outline, bold, target.metrics)
    }

    /// Rasterize a shaped line glyph relative to its baseline. Rendering and hit testing
    /// share exactly the horizontal scale chosen by the shaper.
    pub(crate) fn draw_line(
        &mut self,
        face: &mut Face,
        glyph: u16,
        size: f32,
        stretch: f32,
        mut target: Target,
    ) -> Option<GlyphImage> {
        let glyph = u32::from(glyph);
        target.metrics.baseline = 0;
        if face.color
            && let Some(source) = self.color_source(face, glyph, size)
        {
            let scale = size / (source.placement.height as f32).max(size);
            let image_size = PixelSize {
                width: (source.placement.width as f32 * scale * stretch)
                    .round()
                    .max(1.0) as u32,
                height: (source.placement.height as f32 * scale).round().max(1.0) as u32,
            };
            return Some(GlyphImage {
                format: GlyphFormat::Color,
                size: image_size,
                offset: PixelOffset {
                    x: (source.placement.left as f32 * scale * stretch).round() as i32,
                    y: -(source.placement.top as f32 * scale).round() as i32,
                },
                pixels: resample(&source, image_size),
            });
        }
        let mut outline = face.outline(glyph, size, target.hinting)?;
        if face.synthesis.italic {
            outline.skew(ITALIC_SKEW);
        }
        if stretch < 1.0 {
            outline.stretch(stretch);
        }
        let bold = face.synthesis.bold.then(|| (size / 24.0).max(0.5));
        self.mask(&outline, bold, target.metrics)
    }

    /// Whether the face can draw a glyph in color.
    pub(crate) fn has_color(&mut self, face: &Face, glyph: u32) -> bool {
        face.color && self.color_source(face, glyph, 0.0).is_some()
    }

    fn mask(
        &mut self,
        outline: &Outline,
        bold: Option<f32>,
        metrics: CellMetrics,
    ) -> Option<GlyphImage> {
        outline.ink()?;
        let mut pixels = Vec::new();
        let placement = {
            // The stroke around a synthesized bold reaches further out than the outline.
            let mut mask = Mask::with_scratch(outline.commands.as_slice(), &mut self.scratch);
            mask.origin(Origin::BottomLeft);
            match bold {
                Some(width) => {
                    let stroke = Stroke::new(width);
                    let mut fill = Vec::new();
                    let placement = mask
                        .style(stroke)
                        .inspect(|format, width, height| {
                            pixels.resize(format.buffer_size(width, height), 0);
                        })
                        .render_into(&mut pixels, None);
                    let filled = Mask::with_scratch(outline.commands.as_slice(), &mut self.scratch)
                        .origin(Origin::BottomLeft)
                        .inspect(|format, width, height| {
                            fill.resize(format.buffer_size(width, height), 0);
                        })
                        .render_into(&mut fill, None);
                    unite(&mut pixels, placement, &fill, filled);
                    placement
                }
                None => mask
                    .inspect(|format, width, height| {
                        pixels.resize(format.buffer_size(width, height), 0);
                    })
                    .render_into(&mut pixels, None),
            }
        };
        (placement.width > 0 && placement.height > 0).then_some(GlyphImage {
            format: GlyphFormat::Mask,
            size: PixelSize {
                width: placement.width,
                height: placement.height,
            },
            offset: PixelOffset {
                x: placement.left,
                y: metrics.baseline as i32 - placement.top,
            },
            pixels,
        })
    }

    fn color(&mut self, face: &Face, glyph: u32, fit: Fit, target: Target) -> Option<GlyphImage> {
        let ppem = target.ppem_of(face);
        let source = self.color_source(face, glyph, ppem)?;
        let width = match fit {
            Fit::Natural | Fit::Shrunk { .. } => 1,
            Fit::Cells { width } | Fit::Icon { width, .. } | Fit::Emoji { width } => width,
        };
        let natural = Ink {
            x: 0.0,
            y: 0.0,
            width: f64::from(source.placement.width),
            height: f64::from(source.placement.height),
        };
        let mut rule = Rule::EMOJI;
        rule.max_width = width;
        let place = rule.place(natural, target.frame, width);
        // Each edge goes to its nearest pixel edge, as in Ghostty.
        let (left, right) = (place.x.round(), (place.x + place.width).round());
        let bottom = place.y.round();
        let top = (place.y + place.height).round();
        let size = PixelSize {
            width: (right - left).max(1.0) as u32,
            height: (top - bottom).max(1.0) as u32,
        };
        // Layers are redrawn at their final size; bitmaps are resampled.
        let source = match source.source {
            Source::ColorOutline(_) => {
                self.color_source(face, glyph, ppem * (place.width / natural.width) as f32)?
            }
            _ => source,
        };
        Some(GlyphImage {
            format: GlyphFormat::Color,
            size,
            offset: PixelOffset {
                x: left as i32,
                y: (target.frame.cell_height - top) as i32,
            },
            pixels: resample(&source, size),
        })
    }

    /// The glyph's color layers at `ppem`, or its largest bitmap unscaled.
    fn color_source(&mut self, face: &Face, glyph: u32, ppem: f32) -> Option<Image> {
        let glyph = u16::try_from(glyph).ok()?;
        let font = face.as_swash();
        // Zero asks whether there is anything, at a size where layers have pixels.
        let layers = if ppem > 0.0 { ppem } else { 16.0 };
        let mut scaler = self.scaler.builder(font).size(layers).build();
        let mut image = Image::new();
        if Render::new(&[Source::ColorOutline(0)]).render_into(&mut scaler, glyph, &mut image)
            && !image.data.is_empty()
        {
            return Some(image);
        }
        let mut scaler = self.scaler.builder(font).build();
        let image = scaler.scale_color_bitmap(glyph, StrikeWith::LargestSize)?;
        let pixels = image.placement.width as usize * image.placement.height as usize;
        (pixels > 0 && image.data.len() == pixels * 4).then_some(image)
    }
}

/// The outline where it goes, y up from the baseline.
fn fitted(face: &mut Face, glyph: u32, fit: Fit, target: Target) -> Option<Outline> {
    let ppem = target.ppem_of(face);
    match fit {
        Fit::Natural => face.outline(glyph, ppem, target.hinting),
        Fit::Shrunk { scale } => {
            face.outline(glyph, ppem * f32::from(scale) / 255.0, Hinting::None)
        }
        Fit::Icon { symbol, width } => {
            let rule = symbol_rule(symbol).unwrap_or(&Rule::SYMBOL);
            // Moving or scaling would undo hinting.
            let mut outline = face.outline(glyph, ppem, Hinting::None)?;
            let ink = outline.ink()?;
            place(&mut outline, ink, target, |ink| {
                rule.place(ink, target.frame, width)
            });
            Some(outline)
        }
        Fit::Emoji { width } => {
            let mut outline = face.outline(glyph, ppem, Hinting::None)?;
            let ink = outline.ink()?;
            place(&mut outline, ink, target, |ink| {
                Rule::EMOJI.place(ink, target.frame, width)
            });
            Some(outline)
        }
        Fit::Cells { width } => {
            let mut outline = face.outline(glyph, ppem, target.hinting)?;
            let ink = outline.ink()?;
            let room = f64::from(width) * target.frame.cell_width;
            let height = target.frame.cell_height;
            let advance = face.advance(glyph).unwrap_or(ink.width / f64::from(ppem));
            let shift = if width > 1 {
                // Wide glyphs start at their first cell, as in Ghostty.
                0.0
            } else {
                ((room - advance * f64::from(ppem)) / 2.0).round()
            };
            let bottom = ink.y + target.baseline();
            let fits = ink.x + shift >= -OVERHANG
                && ink.x + shift + ink.width <= room + OVERHANG
                && bottom >= -OVERHANG
                && bottom + ink.height <= height + OVERHANG;
            if fits {
                outline.shift(shift as f32);
                return Some(outline);
            }
            let mut outline = face.outline(glyph, ppem, Hinting::None)?;
            let ink = outline.ink()?;
            place(&mut outline, ink, target, |ink| {
                let scale = (room / ink.width).min(height / ink.height).min(1.0);
                let (width, scaled_height) = (ink.width * scale, ink.height * scale);
                let left = ink.x + shift + (ink.width - width) / 2.0;
                let bottom = ink.y + (ink.height - scaled_height) / 2.0;
                Ink {
                    x: left.clamp(0.0, (room - width).max(0.0)),
                    y: bottom.clamp(0.0, (height - scaled_height).max(0.0)),
                    width,
                    height: scaled_height,
                }
            });
            Some(outline)
        }
    }
}

/// Moves an outline to where `rule` puts its ink, given from the bottom of the cell.
fn place(outline: &mut Outline, ink: Ink, target: Target, rule: impl Fn(Ink) -> Ink) {
    let baseline = target.baseline();
    let placed = rule(Ink {
        y: ink.y + baseline,
        ..ink
    });
    outline.remap(
        ink,
        Ink {
            y: placed.y - baseline,
            ..placed
        },
    );
}

/// The stroke that thickens a face without a bold.
fn bold_stroke(face: &Face, target: Target) -> f32 {
    (f64::from(target.ppem_of(face)) / 24.0).max(0.5) as f32
}

/// Adds a filled mask to the stroke around it.
fn unite(
    stroke: &mut [u8],
    stroke_place: swash::zeno::Placement,
    fill: &[u8],
    fill_place: swash::zeno::Placement,
) {
    let dx = fill_place.left - stroke_place.left;
    let dy = stroke_place.top - fill_place.top;
    for (index, &coverage) in fill.iter().enumerate() {
        let x = (index % fill_place.width as usize) as i32 + dx;
        let y = (index / fill_place.width as usize) as i32 + dy;
        let inside = (0..stroke_place.width as i32).contains(&x)
            && (0..stroke_place.height as i32).contains(&y);
        if inside {
            let pixel = &mut stroke[y as usize * stroke_place.width as usize + x as usize];
            let uncovered = u32::from(255 - *pixel) * u32::from(255 - coverage) / 255;
            *pixel = 255 - uncovered as u8;
        }
    }
}

/// Resizes to straight-alpha RGBA.
fn resample(source: &Image, size: PixelSize) -> Vec<u8> {
    let (width, height) = (source.placement.width, source.placement.height);
    // Layers come premultiplied, bitmaps straight.
    let premultiplied = matches!(source.source, Source::ColorOutline(_));
    let pixels: Vec<[f32; 4]> = source
        .data
        .chunks_exact(4)
        .map(|pixel| {
            let alpha = f32::from(pixel[3]) / 255.0;
            let factor = if premultiplied { 1.0 } else { alpha };
            [
                f32::from(pixel[0]) * factor,
                f32::from(pixel[1]) * factor,
                f32::from(pixel[2]) * factor,
                f32::from(pixel[3]),
            ]
        })
        .collect();
    let columns = weights(width, size.width);
    let rows = weights(height, size.height);
    let mut squeezed = vec![[0.0; 4]; size.width as usize * height as usize];
    for y in 0..height as usize {
        for (x, kernel) in columns.iter().enumerate() {
            squeezed[y * size.width as usize + x] =
                kernel.apply(|column| pixels[y * width as usize + column]);
        }
    }
    let mut out = Vec::with_capacity(size.width as usize * size.height as usize * 4);
    for kernel in &rows {
        for x in 0..size.width as usize {
            let [r, g, b, a] = kernel.apply(|row| squeezed[row * size.width as usize + x]);
            let straight = |channel: f32| {
                if a > 0.0 {
                    (channel * 255.0 / a).round().clamp(0.0, 255.0) as u8
                } else {
                    0
                }
            };
            out.extend([
                straight(r),
                straight(g),
                straight(b),
                a.round().clamp(0.0, 255.0) as u8,
            ]);
        }
    }
    out
}

/// The source pixels one target pixel is made of, along one axis.
struct Kernel {
    first: usize,
    weights: Vec<f32>,
}

impl Kernel {
    fn apply(&self, pixel: impl Fn(usize) -> [f32; 4]) -> [f32; 4] {
        let mut sum = [0.0; 4];
        for (index, weight) in self.weights.iter().enumerate() {
            for (total, channel) in sum.iter_mut().zip(pixel(self.first + index)) {
                *total += channel * weight;
            }
        }
        sum
    }
}

/// Cubic filters as wide as the scale needs. Edge pixels repeat outwards.
fn weights(source: u32, target: u32) -> Vec<Kernel> {
    let scale = f64::from(source) / f64::from(target);
    let stretch = scale.max(1.0);
    // Mitchell-Netravali blurs least without ringing when shrinking; Catmull-Rom is sharper when
    // growing. The same choice as Ghostty's.
    let cubic = if scale > 1.0 {
        Cubic {
            b: 1.0 / 3.0,
            c: 1.0 / 3.0,
        }
    } else {
        Cubic { b: 0.0, c: 0.5 }
    };
    let last_pixel = i64::from(source) - 1;
    (0..target)
        .map(|index| {
            let center = (f64::from(index) + 0.5) * scale - 0.5;
            let start = (center - 2.0 * stretch).ceil() as i64;
            let end = (center + 2.0 * stretch).floor() as i64;
            let first = start.clamp(0, last_pixel);
            let last = end.clamp(0, last_pixel);
            let mut weights = vec![0.0; (last - first + 1) as usize];
            for pixel in start..=end {
                let weight = cubic.at((pixel as f64 - center) / stretch);
                weights[(pixel.clamp(0, last_pixel) - first) as usize] += weight as f32;
            }
            let total: f32 = weights.iter().sum();
            for weight in &mut weights {
                *weight /= total;
            }
            Kernel {
                first: first as usize,
                weights,
            }
        })
        .collect()
}

/// A filter of the Mitchell-Netravali family, two pixels wide to each side.
struct Cubic {
    b: f64,
    c: f64,
}

impl Cubic {
    fn at(&self, distance: f64) -> f64 {
        let Self { b, c } = *self;
        let x = distance.abs();
        let value = if x < 1.0 {
            (12.0 - 9.0 * b - 6.0 * c) * x.powi(3)
                + (12.0 * b + 6.0 * c - 18.0) * x.powi(2)
                + (6.0 - 2.0 * b)
        } else if x < 2.0 {
            -(b + 6.0 * c) * x.powi(3) + (6.0 * b + 30.0 * c) * x.powi(2)
                - (12.0 * b + 48.0 * c) * x
                + (8.0 * b + 24.0 * c)
        } else {
            0.0
        };
        value / 6.0
    }
}
