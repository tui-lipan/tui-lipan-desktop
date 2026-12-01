//! Runs a tui-lipan application in a native window.
//!
//! The only crate an application depends on. It connects the runtime, the window and the renderer.

mod captured;
mod frame_scene;
mod palette;
mod scene;

pub use frame_scene::{FrameScene, HyperlinkRun};
pub use palette::Palette;
pub use scene::CaptureScene;
