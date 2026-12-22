//! When the display system showed a window's frames.

use std::fmt;
use std::time::{Duration, Instant};

use winit::event_loop::OwnedDisplayHandle;
use winit::window::Window;

#[cfg(all(unix, not(target_os = "macos")))]
mod wayland;

/// A frame the display system reports as shown.
#[derive(Clone, Copy, Debug)]
pub struct ShownFrame {
    /// The number [`PresentationFeedback::request`] was given.
    pub frame: u64,
    /// When the frame's first pixel turned to light, as far as the compositor knows.
    pub at: Instant,
    /// Time to the next refresh. `None` when the output has no constant rate.
    pub refresh: Option<Duration>,
    pub evidence: ShownEvidence,
}

/// What a [`ShownFrame::at`] rests on, as the bits of `wp_presentation_feedback.kind`.
///
/// Displays as names joined by `+`, or `none` when the time is only the compositor's own estimate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShownEvidence(pub u32);

impl fmt::Display for ShownEvidence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut any = false;
        for (bit, name) in [
            (1, "vsync"),
            (2, "hw-clock"),
            (4, "hw-completion"),
            (8, "zero-copy"),
        ] {
            if self.0 & bit != 0 {
                f.write_str(if any { "+" } else { "" })?;
                f.write_str(name)?;
                any = true;
            }
        }
        if any { Ok(()) } else { f.write_str("none") }
    }
}

/// Asks the display system when a window's frames were shown. Only Wayland compositors with
/// `wp_presentation` answer.
pub struct PresentationFeedback {
    #[cfg(all(unix, not(target_os = "macos")))]
    native: wayland::Feedback,
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    native: std::convert::Infallible,
}

#[cfg(all(unix, not(target_os = "macos")))]
impl PresentationFeedback {
    pub(crate) fn new(display: &OwnedDisplayHandle, window: &Window) -> Option<Self> {
        let native = wayland::Feedback::new(display, window)?;
        Some(Self { native })
    }

    /// Ask about the frame presented next. Call right before presenting it.
    pub fn request(&self, frame: u64) {
        self.native.request(frame);
    }

    /// The frames reported as shown since the last call. Never blocks. A frame that a newer one
    /// replaced before it was shown is never reported.
    pub fn poll(&mut self) -> Vec<ShownFrame> {
        self.native.poll()
    }
}

#[cfg(not(all(unix, not(target_os = "macos"))))]
impl PresentationFeedback {
    pub(crate) fn new(_: &OwnedDisplayHandle, _: &Window) -> Option<Self> {
        None
    }

    /// Ask about the frame presented next. Call right before presenting it.
    pub fn request(&self, _: u64) {
        match self.native {}
    }

    /// The frames reported as shown since the last call. Never blocks. A frame that a newer one
    /// replaced before it was shown is never reported.
    pub fn poll(&mut self) -> Vec<ShownFrame> {
        match self.native {}
    }
}
