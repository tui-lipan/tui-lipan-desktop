//! The retained, host-neutral description of one frame.
//!
//! A scene holds everything that is on screen, not a delta. [`Damage`] only says which rows differ
//! from the scene last given to the renderer.

use std::fmt;
use std::ops::Range;
use std::rc::Rc;

use tui_lipan_desktop_text::{CellMetrics, PixelRect, PixelSize, PlacedGlyph};

/// A straight-alpha sRGB color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rgba(pub [u8; 4]);

/// A position in physical pixels, y down. Fractional only while something moves.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PixelPoint {
    pub x: f32,
    pub y: f32,
}

/// One frame. Surfaces are ordered back to front.
#[derive(Debug, Clone, PartialEq)]
pub struct Scene {
    pub size: PixelSize,
    pub metrics: CellMetrics,
    /// Fills the window under every surface. Windows are opaque, so its alpha is ignored.
    pub background: Rgba,
    pub surfaces: Vec<Surface>,
    pub cursor: Option<Cursor>,
    /// Every image a surface places, each once.
    pub images: Vec<Image>,
    /// Every recolor a placement applies, each once.
    pub recolors: Vec<Recolor>,
}

/// Identifies a surface from one scene to the next. Unique within a scene.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SurfaceId(pub u64);

/// A per-cell color transform a [`Surface`] applies to every surface below it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BackdropTransform {
    /// Scale each background sRGB channel by `(1.0 - amount)`.
    Dim(f32),
    /// Blend each background sRGB channel toward `color` by `amount`.
    Tint { color: [u8; 3], amount: f32 },
}

/// Exact cache/comparison key for a [`BackdropTransform`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum BackdropKey {
    Dim(u32),
    Tint { color: [u8; 3], amount: u32 },
}

impl BackdropTransform {
    pub(crate) fn key(self) -> BackdropKey {
        match self {
            Self::Dim(amount) => BackdropKey::Dim(amount.clamp(0.0, 1.0).to_bits()),
            Self::Tint { color, amount } => BackdropKey::Tint {
                color,
                amount: amount.clamp(0.0, 1.0).to_bits(),
            },
        }
    }

    /// Transform an sRGB background color, preserving its alpha channel.
    pub(crate) fn apply(self, color: Rgba) -> Rgba {
        let [r, g, b, a] = color.0;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped to 0.0..=255.0 before cast"
        )]
        let rgb = match self {
            Self::Dim(amount) => {
                let scale = 1.0 - amount.clamp(0.0, 1.0);
                let scale_ch = |c: u8| (f32::from(c) * scale).round().clamp(0.0, 255.0) as u8;
                [scale_ch(r), scale_ch(g), scale_ch(b)]
            }
            Self::Tint {
                color: [tr, tg, tb],
                amount,
            } => {
                let alpha = amount.clamp(0.0, 1.0);
                let blend_ch = |c: u8, t: u8| {
                    (f32::from(c) * (1.0 - alpha) + f32::from(t) * alpha)
                        .round()
                        .clamp(0.0, 255.0) as u8
                };
                [blend_ch(r, tr), blend_ch(g, tg), blend_ch(b, tb)]
            }
        };
        Rgba([rgb[0], rgb[1], rgb[2], a])
    }
}

/// Soft drop shadow drawn beneath a [`Surface`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceShadow {
    /// Offset from the surface box in physical pixels (positive right and down).
    pub offset: PixelPoint,
    /// Gaussian blur radius in physical pixels (`>= 0.0`).
    pub blur: f32,
    /// Casting-box expansion (or contraction when negative) in physical pixels.
    pub spread: f32,
    /// Straight-alpha sRGB shadow tint color.
    pub color: [u8; 3],
    /// Peak opacity in `0.0..=1.0`, further scaled by the surface's opacity.
    pub opacity: f32,
}

/// Exact cache/comparison key for a [`SurfaceShadow`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ShadowKey {
    offset_x: u32,
    offset_y: u32,
    blur: u32,
    spread: u32,
    color: [u8; 3],
    opacity: u32,
}

impl SurfaceShadow {
    pub(crate) fn key(self) -> ShadowKey {
        ShadowKey {
            offset_x: self.offset.x.to_bits(),
            offset_y: self.offset.y.to_bits(),
            blur: self.blur.max(0.0).to_bits(),
            spread: self.spread.to_bits(),
            color: self.color,
            opacity: self.opacity.clamp(0.0, 1.0).to_bits(),
        }
    }
}

/// A grid of cells.
#[derive(Debug, Clone, PartialEq)]
pub struct Surface {
    pub id: SurfaceId,
    /// Window position of the top-left cell. Drawn at the nearest whole pixel, so text stays sharp
    /// and cells never separate while the surface moves.
    pub origin: PixelPoint,
    /// In window pixels.
    pub clip: PixelRect,
    /// Applied to the finished surface, so overlapping content does not blend twice.
    pub opacity: f32,
    /// Per-cell color transform applied to surfaces below this one, if any.
    pub backdrop: Option<BackdropTransform>,
    /// Whether [`Self::backdrop`] also reaches text and decorations below, not just backgrounds
    /// and images.
    pub backdrop_text: bool,
    /// Rounded-rectangle corner clip radius in physical pixels (`0.0` for square corners).
    pub corner_radius: f32,
    /// Soft drop shadow drawn beneath the surface, if any.
    pub shadow: Option<SurfaceShadow>,
    /// In window pixels, where [`Self::shadow`] may draw; `None` for the whole window.
    pub shadow_clip: Option<PixelRect>,
    /// In window pixels, the box that clips the body and casts [`Self::shadow`].
    /// Only overlay labels and accents can extend beyond it. With `None`, the surface's
    /// cells define its corners and shadow, and only [`Self::clip`] limits the body.
    pub chrome_box: Option<PixelRect>,
    pub columns: u16,
    pub rows: Vec<Row>,
    /// Drawn over the cell backgrounds: those below text first, then each plane back to front.
    pub images: Vec<ImagePlacement>,
    /// Ordered pixel commands above grid ink, below foreground images. Use full damage
    /// when this display list changes.
    pub primitives: Vec<Primitive>,
    /// What changed inside the rows. A changed origin, clip, opacity, backdrop, corner radius,
    /// shadow or stacking order, a new or removed surface, and any change of images, are noticed
    /// without it.
    pub damage: Damage,
}

/// A display-list entry clipped in surface-local pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct Primitive {
    pub clip: PixelRect,
    pub ink: PrimitiveInk,
}

/// Strength of the exposed edge's glyph mask. Can only increase while the label is visible.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum Outline {
    #[default]
    None,
    Normal,
    Detailed,
}

/// An embedded line straddling a panel edge.
#[derive(Debug, Clone, PartialEq)]
pub struct Label {
    pub row: u16,
    pub content: Row,
    pub background: Rgba,
    pub footer: bool,
    pub overlay: bool,
    pub outline: Outline,
}

/// A drawing operation positioned relative to the surface origin.
#[derive(Debug, Clone, PartialEq)]
pub enum PrimitiveInk {
    Label(Label),
    /// A rounded mark allowed to extend past the panel contour.
    Accent {
        origin: PixelPoint,
        width: f32,
        height: f32,
        radius: f32,
        color: Rgba,
    },
    Box {
        origin: PixelPoint,
        width: f32,
        height: f32,
        radius: f32,
        /// Zero fills the box. Positive values draw an inside stroke.
        stroke: f32,
        color: Rgba,
    },
    /// Glyph offsets are relative to the indicated row and each glyph's first cell.
    Text {
        row: u16,
        glyphs: Vec<Glyph>,
        /// The background under a highlighted run, overriding the grid for coverage correction.
        background: Option<Rgba>,
    },
}

/// One row of a [`Surface`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Row {
    /// Sorted by column, not overlapping. Cells without a run show what is below the surface.
    pub backgrounds: Vec<BackgroundRun>,
    pub glyphs: Vec<Glyph>,
    pub decorations: Vec<Decoration>,
}

impl Row {
    /// The background of a cell, when the row paints one.
    pub(crate) fn background(&self, column: u16) -> Option<&BackgroundRun> {
        let after = (self.backgrounds).partition_point(|run| run.columns.start <= column);
        let run = self.backgrounds.get(after.checked_sub(1)?)?;
        run.columns.contains(&column).then_some(run)
    }
}

/// Cells sharing a background color.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackgroundRun {
    pub columns: Range<u16>,
    pub color: Rgba,
    /// For a translucent panel, how much of the backgrounds below [`Self::color`] hides, out of
    /// 255. Text, images and shadows below never show through. `None` for every other run, which
    /// covers what is below as its color's alpha says.
    pub glass: Option<u8>,
}

/// A placed glyph. The color tints masks; color glyphs ignore it.
///
/// On a translucent window, a mask glyph whose color has the window background's alpha is
/// painted background, like a [`BackgroundRun`] in that alpha: it is drawn with the backgrounds
/// and replaces what is under it by coverage, so its color keeps that alpha instead of adding to
/// the alpha below. Hosts use it for fill glyphs (blocks, powerline shapes) in a background color.
#[derive(Debug, Clone, PartialEq)]
pub struct Glyph {
    pub placed: PlacedGlyph,
    pub color: Rgba,
}

/// A line across a range of cells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decoration {
    pub kind: DecorationKind,
    pub columns: Range<u16>,
    pub color: Rgba,
}

/// Underlines are drawn under the text, the strikethrough over it. Patterns continue from one
/// decoration into the next, whatever their colors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DecorationKind {
    Underline,
    DoubleUnderline,
    CurlyUnderline,
    DottedUnderline,
    DashedUnderline,
    Strikethrough,
}

/// What changed in a surface since the scene last given to the renderer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Damage {
    None,
    Rows(Vec<u16>),
    Full,
}

/// The text cursor, drawn over its surface and under the surfaces above it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor {
    pub surface: SurfaceId,
    pub row: u16,
    pub columns: Range<u16>,
    pub shape: CursorShape,
    pub color: Rgba,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CursorShape {
    /// Text inside the block takes `text`.
    Block {
        text: Rgba,
    },
    Hollow,
    Bar,
    Underline,
}

/// Names an image from one scene to the next, and never another image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ImageId(pub u64);

/// An image at one revision. Its pixels differ only when the revision does.
#[derive(Clone)]
pub struct Image {
    pub id: ImageId,
    pub revision: u64,
    /// Read when the renderer has nothing for this revision, such as after losing the device.
    pub source: Rc<dyn ImageSource>,
}

impl fmt::Debug for Image {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Image")
            .field("id", &self.id)
            .field("revision", &self.revision)
            .finish_non_exhaustive()
    }
}

impl PartialEq for Image {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && self.revision == other.revision
    }
}

/// Where an image's pixels come from.
pub trait ImageSource {
    /// `None` when there are none, which leaves the image undrawn.
    fn pixels(&self) -> Option<ImagePixels<'_>>;
}

/// 8-bit sRGB with straight alpha, in rows from the top.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImagePixels<'a> {
    pub size: PixelSize,
    /// Bytes from one row to the next, at least four per pixel.
    pub stride: usize,
    pub data: &'a [u8],
}

/// Part of an image drawn into a surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImagePlacement {
    pub image: ImageId,
    /// In the image's pixels.
    pub source: PixelRect,
    /// Where `source` is scaled to, in surface pixels: relative to the surface's origin.
    pub dest: PixelRect,
    /// The parts of `dest` that show, in surface pixels. They do not overlap.
    pub visible: Vec<PixelRect>,
    pub plane: ImagePlane,
    /// Parts of `dest` whose pixels are recolored before they are filtered. They do not overlap.
    pub recolored: Vec<RecolorArea>,
}

/// Part of a placement that a recolor applies to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecolorArea {
    /// In surface pixels.
    pub area: PixelRect,
    pub recolor: RecolorId,
}

/// Names a recolor from one scene to the next: the same id is the same table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RecolorId(pub u64);

/// A recolor some placement applies.
#[derive(Clone)]
pub struct Recolor {
    pub id: RecolorId,
    /// Read when the renderer does not have the table.
    pub source: Rc<dyn RecolorSource>,
}

impl fmt::Debug for Recolor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Recolor")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl PartialEq for Recolor {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

/// Where a recolor's table comes from.
pub trait RecolorSource {
    fn table(&self) -> RecolorTable<'_>;
}

/// What a recolor makes of an 8-bit sRGB color, not premultiplied. Alpha stays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecolorTable<'a> {
    /// Value `v` of red, green or blue becomes `channels[0][v]`, `channels[1][v]` or
    /// `channels[2][v]`.
    Channels(&'a [[u8; 256]; 3]),
    /// The color whose channels are in levels `r`, `g` and `b` of `levels` (`value * levels /
    /// 256`) becomes `colors[(r * levels + g) * levels + b]`.
    Cube {
        levels: usize,
        colors: &'a [[u8; 3]],
    },
}

/// Both planes are above cell backgrounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImagePlane {
    BelowText,
    AboveText,
}
