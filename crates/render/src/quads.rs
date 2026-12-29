//! The instances the cell pipelines draw.

use tui_lipan_desktop_text::{GlyphFormat, PixelOffset};

use crate::{area::Area, glyphs::Sprite, scene::Rgba};

/// Bytes of one encoded [`Quad`].
pub(crate) const STRIDE: u64 = 48;

/// Vertex attributes of an encoded [`Quad`], in the order [`Quad::encode`] writes them.
pub(crate) const ATTRIBUTES: [wgpu::VertexAttribute; 5] = wgpu::vertex_attr_array![
    0 => Sint32x4, 1 => Sint32x2, 2 => Uint32x4, 3 => Unorm8x4, 4 => Unorm8x4
];

/// Bytes of one encoded [`ImageQuad`].
pub(crate) const IMAGE_STRIDE: u64 = 56;

/// Vertex attributes of an encoded [`ImageQuad`].
pub(crate) const IMAGE_ATTRIBUTES: [wgpu::VertexAttribute; 4] =
    wgpu::vertex_attr_array![0 => Sint32x4, 1 => Sint32x4, 2 => Float32x4, 3 => Uint32x2];

/// Part of an image: `source`, in texels, scaled to `dest`, drawn where it lies in `area`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ImageQuad {
    pub(crate) area: Area,
    pub(crate) dest: Area,
    pub(crate) source: [f32; 4],
    pub(crate) recolor: crate::recolors::Lookup,
}

impl ImageQuad {
    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        let Area {
            left,
            top,
            right,
            bottom,
        } = self.area;
        let dest = self.dest;
        let dest = [
            dest.left,
            dest.top,
            dest.right.saturating_sub(dest.left),
            dest.bottom.saturating_sub(dest.top),
        ];
        for value in [left, top, right, bottom].into_iter().chain(dest) {
            out.extend_from_slice(&value.to_ne_bytes());
        }
        for value in self.source {
            out.extend_from_slice(&value.to_ne_bytes());
        }
        for value in self.recolor {
            out.extend_from_slice(&value.to_ne_bytes());
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Paint {
    Fill,
    Glyph {
        sprite: Sprite,
        under: Rgba,
    },
    Dotted {
        start: PixelOffset,
        thickness: u32,
    },
    Dashed {
        start: PixelOffset,
    },
    Curly {
        start: PixelOffset,
        thickness: u32,
        height: u32,
        under: Rgba,
    },
    Box {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        radius: f32,
        stroke: f32,
        panel_edge: bool,
    },
    /// Soft analytical drop shadow behind a surface.
    Shadow {
        bounds: Area,
        corner_radius: f32,
        sigma: f32,
    },
    /// The finished surface in the layer target, optionally clipped to a rounded rectangle.
    Layer {
        opacity: f32,
        bounds: Area,
        corner_radius: f32,
    },
}

/// A clipped rectangle. Clipping it further does not change the pixels that remain.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Quad {
    pub(crate) area: Area,
    pub(crate) color: Rgba,
    pub(crate) paint: Paint,
}

impl Quad {
    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        let none = PixelOffset::default();
        let opaque = Rgba([0, 0, 0, u8::MAX]);
        let (kind, anchor, second, third, fourth, under) = match self.paint {
            Paint::Fill => (0, none, 0, 0, 0, opaque),
            Paint::Glyph { sprite, under } => {
                let kind = match sprite.format {
                    GlyphFormat::Mask => 1,
                    GlyphFormat::Color => 2,
                };
                (kind, sprite.texel, u32::from(sprite.page), 0, 0, under)
            }
            Paint::Dotted { start, thickness } => (3, start, thickness, 0, 0, opaque),
            Paint::Dashed { start } => (4, start, 0, 0, 0, opaque),
            Paint::Curly {
                start,
                thickness,
                height,
                under,
            } => (5, start, thickness, height, 0, under),
            Paint::Box {
                x,
                y,
                width,
                height,
                radius,
                stroke,
                panel_edge,
            } => {
                // Both lengths fit in one word in sixteenths of a pixel.
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let fixed = |value: f32| u32::from((value * 16.0).round() as u16);
                let anchor = PixelOffset {
                    x: i32::from_ne_bytes(x.to_ne_bytes()),
                    y: i32::from_ne_bytes(y.to_ne_bytes()),
                };
                (
                    if panel_edge { 8 } else { 7 },
                    anchor,
                    width.to_bits(),
                    height.to_bits(),
                    fixed(radius) | (fixed(stroke) << 16),
                    opaque,
                )
            }
            Paint::Shadow {
                bounds,
                corner_radius,
                sigma,
            } => {
                let w = u32::try_from(bounds.right.saturating_sub(bounds.left))
                    .unwrap_or(0)
                    .min(u32::from(u16::MAX));
                let h = u32::try_from(bounds.bottom.saturating_sub(bounds.top))
                    .unwrap_or(0)
                    .min(u32::from(u16::MAX));
                (
                    6,
                    PixelOffset {
                        x: bounds.left,
                        y: bounds.top,
                    },
                    w | (h << 16),
                    corner_radius.to_bits(),
                    sigma.to_bits(),
                    opaque,
                )
            }
            Paint::Layer {
                opacity,
                bounds,
                corner_radius,
            } => {
                let w = u32::try_from(bounds.right.saturating_sub(bounds.left)).unwrap_or(0);
                let h = u32::try_from(bounds.bottom.saturating_sub(bounds.top)).unwrap_or(0);
                (
                    w,
                    PixelOffset {
                        x: bounds.left,
                        y: bounds.top,
                    },
                    h,
                    corner_radius.to_bits(),
                    opacity.to_bits(),
                    opaque,
                )
            }
        };
        let Area {
            left,
            top,
            right,
            bottom,
        } = self.area;
        for value in [left, top, right, bottom, anchor.x, anchor.y] {
            out.extend_from_slice(&value.to_ne_bytes());
        }
        for value in [kind, second, third, fourth] {
            out.extend_from_slice(&u32::to_ne_bytes(value));
        }
        out.extend_from_slice(&self.color.0);
        out.extend_from_slice(&under.0);
    }
}
