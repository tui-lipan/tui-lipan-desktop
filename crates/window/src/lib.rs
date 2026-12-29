//! The native event loop, input translation and platform window services.

mod accessibility;
mod activation;
mod chrome;
mod clipboard;
mod color_scheme;
mod dnd;
mod drag_drop;
mod geometry;
mod host;
mod icon;
mod input;
mod notification;
#[cfg(target_os = "macos")]
mod open_documents;
mod placement;
mod presentation;
mod services;
mod url;
#[cfg(all(unix, not(target_os = "macos")))]
mod wayland;

pub use accessibility::AccessibilityTree;
pub use chrome::MacosTitlebar;
pub use clipboard::{
    ClipboardContent, ClipboardEvent, ClipboardFormat, ClipboardImage, ClipboardOutcome,
    ClipboardRequestId, ClipboardSelection, ClipboardService, DEFAULT_READ_TIMEOUT,
    MAX_CLIPBOARD_IMAGE_RGBA_BYTES, MAX_CLIPBOARD_PNG_BYTES,
};
pub use dnd::DndInput;
pub use geometry::GeometryFile;
pub use host::{
    DrawStatus, Schedule, SurfaceTarget, Update, Viewport, Waker, WindowApp, WindowError,
    WindowOptions, run, run_with_geometry,
};
pub use icon::{WindowIcon, WindowIconError};
#[cfg(feature = "key-fixtures")]
pub use input::RecordedInput;
pub use input::{
    CellPointer, Input, InputTranslator, KeyReport, MacosOptionAsAlt, ModifiersReport, NativeKey,
    Pointer, ScrollDelta,
};
pub use notification::{
    Notification, NotificationEvent, NotificationId, NotificationOutcome, NotificationRequestId,
    NotificationService, NotificationTimeout, NotificationUrgency, escape_markup,
    sanitize_plain_body, sanitize_plain_text,
};
pub use presentation::{PresentationFeedback, ShownEvidence, ShownFrame};
pub use services::{
    Attention, ColorScheme, PhysicalRect, PointerCursor, ServiceError, WindowServices,
};
pub use url::{UrlEvent, UrlOpenId, UrlOpener, validate_url};
