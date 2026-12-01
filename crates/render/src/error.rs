//! What can go wrong while drawing.

use tui_lipan_desktop_text::PixelSize;

/// A failed render. The renderer stays usable: the next call rebuilds what was lost and draws
/// everything.
#[derive(Debug, thiserror::Error)]
pub enum RenderError {
    #[error("no usable GPU: {0}")]
    NoAdapter(String),
    #[error("the GPU refused a device: {0}")]
    NoDevice(String),
    #[error("cannot draw into the window: {0}")]
    Surface(String),
    #[error("the GPU is out of memory")]
    OutOfMemory,
    #[error("the GPU device was lost: {0}")]
    DeviceLost(String),
    #[error("{}x{} pixels is larger than the GPU's {max}", .size.width, .size.height)]
    TooLarge { size: PixelSize, max: u32 },
    #[error("there is no drawn scene to read")]
    NothingDrawn,
    #[error("reading pixels back failed: {0}")]
    ReadBack(String),
    #[error("a bug in the renderer: {0}")]
    Internal(String),
}
