//! Draws a scene of cell surfaces, images and a cursor with wgpu.
//!
//! Draws into any window handle it is given, or offscreen. It never sees a window event or a
//! tui-lipan type.

mod area;
mod blend;
mod damage;
mod error;
mod glass;
mod glyphs;
mod gpu;
mod labels;
mod layout;
mod paint;
mod pixels;
mod quads;
mod recolors;
mod renderer;
mod scene;
mod textures;
mod window;

#[cfg(test)]
extern crate self as tui_lipan_desktop_render;

pub use error::RenderError;
pub use gpu::{AdapterChoice, AdapterInfo, Warmup, WarmupStatus};
pub use labels::LabelProtection;
pub use pixels::Pixels;
pub use renderer::{GpuContext, Outcome, Renderer, Skip, WindowTarget};
pub use scene::{
    BackdropTransform, BackgroundRun, Cursor, CursorShape, Damage, Decoration, DecorationKind,
    Glyph, Image, ImageId, ImagePixels, ImagePlacement, ImagePlane, ImageSource, Label, Outline,
    PixelPoint, Primitive, PrimitiveInk, Recolor, RecolorArea, RecolorId, RecolorSource,
    RecolorTable, Rgba, Row, Scene, Surface, SurfaceId, SurfaceShadow,
};
pub use window::PresentTiming;
