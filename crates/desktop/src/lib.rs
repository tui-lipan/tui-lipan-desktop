//! Runs a `tui-lipan` application in a native window.
//!
//! The only crate an application depends on. It connects the runtime, the window and the renderer.

mod app;
mod drag_label;
mod font;
mod input;
mod metrics;
mod palette;
mod scene;
mod services;
mod translucency;

pub use app::{
    CAPTURE_DELAY_ENV, CAPTURE_ENV, CAPTURE_EXIT_ENV, CaptureOptions, DesktopError, DesktopOptions,
    OffscreenOptions, OpenDocumentsHandler, ThemePalette, WindowSize, launch_activation_token,
    render_offscreen, render_offscreen_with_props, run, run_with_props,
};
pub use palette::Palette;
pub use scene::{FrameScene, HyperlinkRun};
pub use translucency::TranslucentCells;
pub use tui_lipan_desktop_render::RenderError;
pub use tui_lipan_desktop_text::{
    FontConfig, FontError, Fonts, LogicalPx, PixelSize, ScaleFactor, SystemFontSnapshot,
    SystemFonts,
};
pub use tui_lipan_desktop_window::{
    ColorScheme, MacosOptionAsAlt, MacosTitlebar, WindowIcon, WindowIconError,
};
