use std::marker::PhantomData;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use thiserror::Error;
use tui_lipan::PointerShape;
use tui_lipan::automation::SemanticTree;
use tui_lipan::host::{ActivationOutcome, ActivationToken, HostWindowId, Reply, WindowFullscreen};
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event_loop::OwnedDisplayHandle;
use winit::window::{CursorIcon, Fullscreen, Theme, UserAttentionType, Window};

use crate::accessibility::AccessibilityAdapter;
use crate::activation::Activation;
use crate::chrome::{self, MacosTitlebar};
use crate::clipboard::ClipboardService;
use crate::host::{Viewport, WindowOptions, combine_insets};
use crate::notification::NotificationService;
use crate::presentation::PresentationFeedback;
use crate::url::UrlOpener;

/// Errors reported by native host services.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum ServiceError {
    /// The current platform or session does not support this service.
    #[error("{service} is not supported on this platform")]
    Unsupported { service: &'static str },
    /// The caller supplied an invalid request.
    #[error("invalid {service} request: {reason}")]
    InvalidInput {
        service: &'static str,
        reason: String,
    },
    /// The platform service failed to complete the request.
    #[error("{service} failed: {detail}")]
    Failed {
        service: &'static str,
        detail: String,
    },
    /// The platform service did not reply before its deadline.
    #[error("{service} timed out")]
    TimedOut { service: &'static str },
}

/// Desired pointer appearance over the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PointerCursor {
    /// Show the given system pointer shape.
    Shape(PointerShape),
    /// Hide the pointer while it is inside the window.
    Hidden,
}

impl Default for PointerCursor {
    fn default() -> Self {
        Self::Shape(PointerShape::Default)
    }
}

impl From<PointerShape> for PointerCursor {
    fn from(shape: PointerShape) -> Self {
        Self::Shape(shape)
    }
}

/// A rectangle in physical pixels relative to the window's content origin.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PhysicalRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl PhysicalRect {
    /// Builds the physical pixel rectangle for one grid cell.
    pub fn from_cell(column: u16, row: u16, cell_pixels: [u32; 2]) -> Self {
        let [width, height] = cell_pixels;
        let x = u32::from(column).saturating_mul(width);
        let y = u32::from(row).saturating_mul(height);
        Self {
            x: i32::try_from(x).unwrap_or(i32::MAX),
            y: i32::try_from(y).unwrap_or(i32::MAX),
            width,
            height,
        }
    }
}

/// Urgency of a user-attention request (bell, taskbar flash or dock bounce).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Attention {
    /// Inform the user without insisting.
    Informational,
    /// Insist on user attention until the window is focused.
    Critical,
}

impl From<Attention> for UserAttentionType {
    fn from(value: Attention) -> Self {
        match value {
            Attention::Informational => Self::Informational,
            Attention::Critical => Self::Critical,
        }
    }
}

/// System or window appearance preference.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ColorScheme {
    Light,
    Dark,
}

impl From<Theme> for ColorScheme {
    fn from(theme: Theme) -> Self {
        match theme {
            Theme::Light => Self::Light,
            Theme::Dark => Self::Dark,
        }
    }
}

impl From<ColorScheme> for Theme {
    fn from(scheme: ColorScheme) -> Self {
        match scheme {
            ColorScheme::Light => Self::Light,
            ColorScheme::Dark => Self::Dark,
        }
    }
}

struct ChromeState {
    titlebar: MacosTitlebar,
    transparent: bool,
    background: Option<[u8; 3]>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ImeTogglePolicy {
    #[default]
    Immediate,
    Deferred,
}

#[derive(Default)]
struct ImeState {
    allowed: bool,
    applied: bool,
    policy: ImeTogglePolicy,
    toggled: bool,
    caret: Option<PhysicalRect>,
    caret_applied: Option<PhysicalRect>,
}

impl ImeState {
    fn sync_allowed(&mut self, window: &Window, origin: [u32; 2]) -> bool {
        if self.applied == self.allowed || self.policy == ImeTogglePolicy::Deferred {
            return false;
        }
        self.applied = self.allowed;
        self.toggled = true;
        window.set_ime_allowed(self.allowed);
        if self.allowed {
            self.sync_caret(window, origin, true);
        } else {
            self.caret_applied = None;
        }
        true
    }

    fn sync_caret(&mut self, window: &Window, origin: [u32; 2], force: bool) {
        if let Some(mut rect) = self.caret.filter(|_| self.applied) {
            rect.x = rect
                .x
                .saturating_add(i32::try_from(origin[0]).unwrap_or(i32::MAX));
            rect.y = rect
                .y
                .saturating_add(i32::try_from(origin[1]).unwrap_or(i32::MAX));
            if force || self.caret_applied != Some(rect) {
                apply_ime_caret(window, rect);
                self.caret_applied = Some(rect);
            }
        }
    }
}

pub(crate) struct WindowServiceState {
    title: String,
    pointer: PointerCursor,
    ime: ImeState,
    attention_requested: bool,
    pub(crate) activation: Activation,
    display: OwnedDisplayHandle,
    focused: bool,
    color_scheme: Option<ColorScheme>,
    theme_override: Option<ColorScheme>,
    chrome: ChromeState,
    window_padding: [u16; 2],
}

impl WindowServiceState {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        title: String,
        theme_override: Option<ColorScheme>,
        color_scheme: Option<ColorScheme>,
        focused: bool,
        display: OwnedDisplayHandle,
        titlebar: MacosTitlebar,
        transparent: bool,
        window_padding: [u16; 2],
    ) -> Self {
        Self {
            title,
            pointer: PointerCursor::default(),
            ime: ImeState::default(),
            attention_requested: false,
            activation: Activation::default(),
            display,
            focused,
            color_scheme,
            theme_override,
            chrome: ChromeState {
                titlebar,
                transparent,
                background: None,
            },
            window_padding,
        }
    }

    pub(crate) fn window_padding(&self) -> [u16; 2] {
        self.window_padding
    }

    pub(crate) fn sync_ime_allowed(&mut self, window: &Window, origin: [u32; 2]) -> bool {
        self.ime.sync_allowed(window, origin)
    }

    pub(crate) fn set_ime_defer_toggle(
        &mut self,
        defer: bool,
        window: &Window,
        origin: [u32; 2],
    ) -> bool {
        self.ime.policy = if defer {
            ImeTogglePolicy::Deferred
        } else {
            ImeTogglePolicy::Immediate
        };
        if defer {
            false
        } else {
            self.ime.sync_allowed(window, origin)
        }
    }

    pub(crate) fn take_ime_toggled(&mut self) -> bool {
        std::mem::take(&mut self.ime.toggled)
    }

    pub(crate) fn sync_ime_caret(&mut self, window: &Window, origin: [u32; 2], force: bool) {
        self.ime.sync_caret(window, origin, force);
    }

    pub(crate) fn on_focus_changed(&mut self, window: &Window, focused: bool) {
        self.focused = focused;
        self.finish_activation(window, Instant::now());
        if focused && self.attention_requested {
            // X11 keeps WM_HINTS urgency set until explicitly cleared.
            window.request_user_attention(None);
            self.attention_requested = false;
        }
    }

    pub(crate) fn finish_activation(&mut self, window: &Window, now: Instant) {
        self.attention_requested |= self.activation.finish(window, self.focused, now);
    }

    pub(crate) fn set_system_color_scheme(&mut self, scheme: Option<ColorScheme>) -> bool {
        if self.color_scheme == scheme {
            return false;
        }
        self.color_scheme = scheme;
        true
    }
}

#[derive(Debug)]
pub(crate) enum WindowCommand {
    Open {
        id: HostWindowId,
        options: WindowOptions,
    },
    Focus(HostWindowId),
    Close(HostWindowId),
}

pub(crate) struct WindowCommands {
    next_id: AtomicU64,
    pending: Vec<WindowCommand>,
}

impl WindowCommands {
    pub(crate) fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            pending: Vec::new(),
        }
    }

    pub(crate) fn alloc_id(&self) -> HostWindowId {
        HostWindowId(self.next_id.fetch_add(1, Ordering::Relaxed))
    }

    pub(crate) fn drain(&mut self) -> Vec<WindowCommand> {
        std::mem::take(&mut self.pending)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}

/// Event-loop-thread services tied to an active native window.
pub struct WindowServices<'a> {
    window: &'a Arc<Window>,
    state: &'a mut WindowServiceState,
    accessibility: &'a mut AccessibilityAdapter,
    clipboard: &'a Arc<ClipboardService>,
    urls: &'a UrlOpener,
    notifications: &'a NotificationService,
    drag_and_drop: &'a crate::dnd::DragAndDrop,
    id: HostWindowId,
    commands: &'a mut WindowCommands,
    viewport: Viewport,
    _not_send_sync: PhantomData<*const ()>,
}

impl<'a> WindowServices<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        window: &'a Arc<Window>,
        state: &'a mut WindowServiceState,
        accessibility: &'a mut AccessibilityAdapter,
        clipboard: &'a Arc<ClipboardService>,
        urls: &'a UrlOpener,
        notifications: &'a NotificationService,
        drag_and_drop: &'a crate::dnd::DragAndDrop,
        id: HostWindowId,
        commands: &'a mut WindowCommands,
        viewport: Viewport,
    ) -> Self {
        Self {
            window,
            state,
            accessibility,
            clipboard,
            urls,
            notifications,
            drag_and_drop,
            id,
            commands,
            viewport,
            _not_send_sync: PhantomData,
        }
    }

    /// The window these services act on.
    pub fn id(&self) -> HostWindowId {
        self.id
    }

    /// Whether this window can drag and drop through the protocol.
    pub fn drag_and_drop_supported(&self) -> bool {
        self.drag_and_drop.supported()
    }

    /// Carry out a drag-and-drop command from the app in this window. What it causes arrives as
    /// [`Input::DragAndDrop`](crate::Input::DragAndDrop).
    pub fn drag_and_drop(&mut self, command: tui_lipan::dnd::TaggedCommand) {
        self.drag_and_drop.command(self.id, command);
    }

    /// Queues creation of a new native OS window and returns its assigned [`HostWindowId`].
    pub fn open_window(&mut self, options: WindowOptions) -> HostWindowId {
        let id = self.commands.alloc_id();
        self.commands
            .pending
            .push(WindowCommand::Open { id, options });
        id
    }

    /// Requests that the compositor focus an existing window.
    pub fn focus_window(&mut self, id: HostWindowId) {
        self.commands.pending.push(WindowCommand::Focus(id));
    }

    /// Requests that an existing window be closed.
    pub fn close_window(&mut self, id: HostWindowId) {
        self.commands.pending.push(WindowCommand::Close(id));
    }

    /// Whether an assistive technology has activated accessibility for this window.
    ///
    /// When `false`, callers should skip projecting `SemanticTree` completely.
    pub fn accessibility_active(&self) -> bool {
        self.accessibility.is_active()
    }

    /// Whether the platform requested an initial accessibility tree that has not been published yet.
    pub fn accessibility_needs_initial_tree(&self) -> bool {
        self.accessibility.needs_initial_tree()
    }

    /// Incrementally publishes `tree` to the platform accessibility adapter when active.
    pub fn update_accessibility(&mut self, tree: &SemanticTree, cell_pixels: [u32; 2]) {
        self.accessibility
            .update(tree, &self.state.title, cell_pixels, self.viewport);
    }

    /// Non-blocking clipboard and primary-selection service.
    pub fn clipboard(&self) -> &ClipboardService {
        self.clipboard
    }

    /// Shared handle to the process-lifetime clipboard service.
    pub fn clipboard_handle(&self) -> Arc<ClipboardService> {
        Arc::clone(self.clipboard)
    }

    /// Non-blocking shell-free URL opener.
    pub fn urls(&self) -> &UrlOpener {
        self.urls
    }

    /// Non-blocking desktop notification service.
    pub fn notifications(&self) -> &NotificationService {
        self.notifications
    }

    /// Reports when this window's frames were shown. `None` where the platform cannot tell.
    pub fn presentation_feedback(&self) -> Option<PresentationFeedback> {
        PresentationFeedback::new(&self.state.display, self.window)
    }

    /// Current window viewport in physical pixels and scale factor.
    pub fn viewport(&self) -> Viewport {
        self.viewport
    }

    /// Requests a new window content size in physical pixels.
    pub fn request_physical_size(&mut self, physical_size: [u32; 2]) {
        let _ = self.window.request_inner_size(PhysicalSize::new(
            physical_size[0].max(1),
            physical_size[1].max(1),
        ));
    }

    /// Update the decoration colors from the frame's resolved background.
    pub fn set_chrome_background(&mut self, background: [u8; 3]) {
        if self.state.chrome.background != Some(background) {
            self.state.chrome.background = Some(background);
            chrome::update(
                self.window,
                self.state.chrome.titlebar,
                background,
                self.state.chrome.transparent,
            );
        }
    }

    /// Update whether this window requests compositor transparency and re-apply chrome tinting.
    pub fn set_transparent(&mut self, transparent: bool) {
        if self.state.chrome.transparent != transparent {
            self.state.chrome.transparent = transparent;
            self.window.set_transparent(transparent);
            if let Some(background) = self.state.chrome.background {
                chrome::update(
                    self.window,
                    self.state.chrome.titlebar,
                    background,
                    transparent,
                );
            }
        }
    }

    /// Update logical-pixel padding `[horizontal, vertical]` around the content grid and return
    /// the updated viewport.
    pub fn set_window_padding(&mut self, padding: [u16; 2]) -> Viewport {
        if self.state.window_padding != padding {
            self.state.window_padding = padding;
            self.viewport.insets = combine_insets(
                chrome::insets(self.window, self.state.chrome.titlebar, self.viewport.scale),
                padding,
                self.viewport.scale,
            );
            self.state
                .sync_ime_caret(self.window, self.viewport.content_origin(), true);
        }
        self.viewport
    }

    /// Update this window's fullscreen state.
    pub fn set_fullscreen(&mut self, fullscreen: WindowFullscreen) {
        let target = match fullscreen {
            WindowFullscreen::Enter => Some(Fullscreen::Borderless(None)),
            WindowFullscreen::Exit => None,
            WindowFullscreen::Toggle => {
                if self.window.fullscreen().is_some() {
                    None
                } else {
                    Some(Fullscreen::Borderless(None))
                }
            }
        };
        self.window.set_fullscreen(target);
    }

    /// Current window title.
    pub fn title(&self) -> &str {
        &self.state.title
    }

    /// Updates the window title when it differs from the current one.
    pub fn set_title(&mut self, title: &str) {
        if self.state.title != title {
            self.state.title.clear();
            self.state.title.push_str(title);
            self.window.set_title(title);
        }
    }

    /// Current pointer appearance over the window.
    pub fn pointer(&self) -> PointerCursor {
        self.state.pointer
    }

    /// Updates the pointer shape or hides the pointer inside the window.
    pub fn set_pointer(&mut self, cursor: PointerCursor) {
        if self.state.pointer == cursor {
            return;
        }
        let was_hidden = self.state.pointer == PointerCursor::Hidden;
        match cursor {
            PointerCursor::Shape(shape) => {
                // Set the icon before revealing so the previous shape does not flash.
                self.window.set_cursor(cursor_icon(shape));
                if was_hidden {
                    self.window.set_cursor_visible(true);
                }
            }
            PointerCursor::Hidden => {
                self.window.set_cursor_visible(false);
            }
        }
        self.state.pointer = cursor;
    }

    /// Whether the window currently accepts IME composition.
    pub fn ime_allowed(&self) -> bool {
        self.state.ime.allowed
    }

    /// Enables or disables IME composition for the window.
    pub fn set_ime_allowed(&mut self, allowed: bool) {
        if self.state.ime.allowed == allowed {
            return;
        }
        self.state.ime.allowed = allowed;
        self.state
            .sync_ime_allowed(self.window, self.viewport.content_origin());
    }

    /// Last reported IME caret rectangle in physical pixels.
    pub fn ime_caret(&self) -> Option<PhysicalRect> {
        self.state.ime.caret
    }

    /// Reports the caret rectangle for IME candidate placement.
    pub fn set_ime_caret(&mut self, rect: PhysicalRect) {
        self.state.ime.caret = Some(rect);
        self.state
            .sync_ime_caret(self.window, self.viewport.content_origin(), false);
    }

    /// Bring the existing window forward, or request attention if focus does not arrive.
    pub fn activate(&mut self, token: Option<ActivationToken>, reply: Reply<ActivationOutcome>) {
        self.request_activation(token, Some(reply));
    }

    /// Brings the window forward as [`activate`](Self::activate) does, without telling anyone
    /// how it went.
    pub fn raise(&mut self, token: Option<ActivationToken>) {
        self.request_activation(token, None);
    }

    fn request_activation(
        &mut self,
        token: Option<ActivationToken>,
        reply: Option<Reply<ActivationOutcome>>,
    ) {
        self.state.attention_requested |=
            self.state
                .activation
                .request(self.window, &self.state.display, token, reply);
    }

    /// Requests user attention (bell) or clears an active request with `None`.
    pub fn request_attention(&mut self, attention: Option<Attention>) {
        if let Some(level) = attention {
            self.window.request_user_attention(Some(level.into()));
            self.state.attention_requested = !self.state.focused;
        } else {
            self.window.request_user_attention(None);
            self.state.attention_requested = false;
        }
    }

    /// Current system color scheme, if reported by the platform.
    pub fn color_scheme(&self) -> Option<ColorScheme> {
        self.state.color_scheme
    }

    /// Current window-chrome theme override (`None` follows the system).
    pub fn theme_override(&self) -> Option<ColorScheme> {
        self.state.theme_override
    }

    /// Overrides the window-chrome theme, or passes `None` to follow the system theme.
    pub fn set_theme_override(&mut self, theme: Option<ColorScheme>) {
        if self.state.theme_override == theme {
            return;
        }
        self.state.theme_override = theme;
        self.window.set_theme(theme.map(Into::into));
        #[cfg(not(all(unix, not(target_os = "macos"))))]
        if theme.is_none()
            && let Some(system) = self.window.theme().map(ColorScheme::from)
        {
            self.state.color_scheme = Some(system);
        }
    }
}

fn apply_ime_caret(window: &Window, rect: PhysicalRect) {
    window.set_ime_cursor_area(
        PhysicalPosition::new(rect.x, rect.y),
        PhysicalSize::new(rect.width, rect.height),
    );
}

/// Maps every `tui-lipan` pointer shape to its exact `winit` cursor icon.
pub(crate) fn cursor_icon(shape: PointerShape) -> CursorIcon {
    match shape {
        PointerShape::Alias => CursorIcon::Alias,
        PointerShape::AllScroll => CursorIcon::AllScroll,
        PointerShape::Cell => CursorIcon::Cell,
        PointerShape::Copy => CursorIcon::Copy,
        PointerShape::Crosshair => CursorIcon::Crosshair,
        PointerShape::Default => CursorIcon::Default,
        PointerShape::EResize => CursorIcon::EResize,
        PointerShape::EwResize => CursorIcon::EwResize,
        PointerShape::Grab => CursorIcon::Grab,
        PointerShape::Grabbing => CursorIcon::Grabbing,
        PointerShape::Help => CursorIcon::Help,
        PointerShape::Move => CursorIcon::Move,
        PointerShape::NResize => CursorIcon::NResize,
        PointerShape::NeResize => CursorIcon::NeResize,
        PointerShape::NeswResize => CursorIcon::NeswResize,
        PointerShape::NoDrop => CursorIcon::NoDrop,
        PointerShape::NotAllowed => CursorIcon::NotAllowed,
        PointerShape::NsResize => CursorIcon::NsResize,
        PointerShape::NwResize => CursorIcon::NwResize,
        PointerShape::NwseResize => CursorIcon::NwseResize,
        PointerShape::Pointer => CursorIcon::Pointer,
        PointerShape::Progress => CursorIcon::Progress,
        PointerShape::SResize => CursorIcon::SResize,
        PointerShape::SeResize => CursorIcon::SeResize,
        PointerShape::SwResize => CursorIcon::SwResize,
        PointerShape::Text => CursorIcon::Text,
        PointerShape::VerticalText => CursorIcon::VerticalText,
        PointerShape::WResize => CursorIcon::WResize,
        PointerShape::Wait => CursorIcon::Wait,
        PointerShape::ZoomIn => CursorIcon::ZoomIn,
        PointerShape::ZoomOut => CursorIcon::ZoomOut,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_lipan_pointer_shape_maps_to_its_matching_cursor_name() {
        const ALL: [PointerShape; 31] = [
            PointerShape::Alias,
            PointerShape::AllScroll,
            PointerShape::Cell,
            PointerShape::Copy,
            PointerShape::Crosshair,
            PointerShape::Default,
            PointerShape::EResize,
            PointerShape::EwResize,
            PointerShape::Grab,
            PointerShape::Grabbing,
            PointerShape::Help,
            PointerShape::Move,
            PointerShape::NResize,
            PointerShape::NeResize,
            PointerShape::NeswResize,
            PointerShape::NoDrop,
            PointerShape::NotAllowed,
            PointerShape::NsResize,
            PointerShape::NwResize,
            PointerShape::NwseResize,
            PointerShape::Pointer,
            PointerShape::Progress,
            PointerShape::SResize,
            PointerShape::SeResize,
            PointerShape::SwResize,
            PointerShape::Text,
            PointerShape::VerticalText,
            PointerShape::WResize,
            PointerShape::Wait,
            PointerShape::ZoomIn,
            PointerShape::ZoomOut,
        ];

        for shape in ALL {
            assert_eq!(cursor_icon(shape).name(), shape.as_str());
        }
    }

    #[test]
    fn cell_caret_rect_scales_and_saturates_without_overflow() {
        assert_eq!(
            PhysicalRect::from_cell(10, 4, [9, 19]),
            PhysicalRect {
                x: 90,
                y: 76,
                width: 9,
                height: 19,
            }
        );
        assert_eq!(
            PhysicalRect::from_cell(u16::MAX, u16::MAX, [u32::MAX, 20]),
            PhysicalRect {
                x: i32::MAX,
                y: 65_535 * 20,
                width: u32::MAX,
                height: 20,
            }
        );
    }
}
