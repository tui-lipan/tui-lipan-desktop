use std::collections::HashMap;
use std::error::Error;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use accesskit_winit::{Event as AccessKitEvent, WindowEvent as AccessKitWindowEvent};
use thiserror::Error;
use tui_lipan::host::HostWindowId;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::error::{EventLoopError, OsError};
use winit::event::{Ime, WindowEvent};
use winit::event_loop::{
    ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy, OwnedDisplayHandle,
};
use winit::raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, WindowHandle,
};
use winit::window::{Window, WindowId};

use crate::accessibility::AccessibilityAdapter;
use crate::chrome::{self, MacosTitlebar};
use crate::clipboard::ClipboardService;
use crate::color_scheme::ColorSchemeWatcher;
use crate::dnd::DndInput;
use crate::drag_drop::DroppedFiles;
use crate::geometry::GeometryFile;
use crate::icon::WindowIcon;
use crate::input::{Input, InputTranslator, KeyReport, MacosOptionAsAlt};
use crate::notification::NotificationService;
use crate::services::{
    ColorScheme, WindowCommand, WindowCommands, WindowServiceState, WindowServices,
};
use crate::url::UrlOpener;

/// A window renderer can own this handle for as long as it uses the surface.
#[derive(Clone, Debug)]
pub struct SurfaceTarget(Arc<Window>);

impl HasWindowHandle for SurfaceTarget {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        self.0.window_handle()
    }
}

impl HasDisplayHandle for SurfaceTarget {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        self.0.display_handle()
    }
}

#[derive(Debug)]
pub(crate) enum LoopEvent {
    /// Wake one specific window (`Some(id)`), or all open windows (`None`).
    Wake(Option<HostWindowId>),
    /// Shared process services (color scheme, clipboard, URLs, notifications) have pending events.
    ServiceReady,
    AccessKit(AccessKitEvent),
    #[cfg(target_os = "macos")]
    OpenDocuments(Vec<PathBuf>),
    #[cfg(all(unix, not(target_os = "macos")))]
    EnableAccessibility,
}

impl From<AccessKitEvent> for LoopEvent {
    fn from(event: AccessKitEvent) -> Self {
        Self::AccessKit(event)
    }
}

/// Wakes the host from any thread. Calls can be batched in one application update.
#[derive(Clone, Debug)]
pub struct Waker {
    proxy: EventLoopProxy<LoopEvent>,
    target: Option<HostWindowId>,
    service: bool,
}

impl Waker {
    fn all(proxy: EventLoopProxy<LoopEvent>) -> Self {
        Self {
            proxy,
            target: None,
            service: false,
        }
    }

    fn service(proxy: EventLoopProxy<LoopEvent>) -> Self {
        Self {
            proxy,
            target: None,
            service: true,
        }
    }

    /// Returns a waker targeted at one specific window so idle sibling windows stay asleep.
    #[must_use]
    pub fn for_window(&self, id: HostWindowId) -> Self {
        Self {
            proxy: self.proxy.clone(),
            target: Some(id),
            service: false,
        }
    }

    /// Returns false once the event loop has closed.
    pub fn wake(&self) -> bool {
        let event = if self.service {
            LoopEvent::ServiceReady
        } else {
            LoopEvent::Wake(self.target)
        };
        self.proxy.send_event(event).is_ok()
    }
}

#[derive(Clone, Debug)]
pub struct WindowOptions {
    /// A compositor token to use when creating the window.
    pub activation_token: Option<tui_lipan::host::ActivationToken>,
    /// Application ID used by Wayland, as the X11 window class, and as the AUMID of Windows
    /// notifications.
    pub app_id: Option<String>,
    pub title: String,
    /// Initial width and height in logical pixels.
    pub logical_size: [f64; 2],
    /// Inner padding `[horizontal, vertical]` around the content grid in logical pixels.
    pub window_padding: [u16; 2],
    /// Optional window-chrome theme override (`None` follows the system theme).
    pub theme: Option<ColorScheme>,
    /// Request a compositor-alpha transparent window surface (Wayland, composited X11, macOS).
    pub transparent: bool,
    /// Whether either macOS Option key acts as Alt.
    pub macos_option_as_alt: MacosOptionAsAlt,
    /// Title bar style on macOS.
    pub macos_titlebar: MacosTitlebar,
    /// Application icon sent to platforms that support a runtime icon.
    pub icon: Option<WindowIcon>,
    /// Open with the window's top-left corner at the pointer, where the platform allows it.
    pub at_pointer: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport {
    /// Current width and height in physical pixels.
    pub physical_size: [u32; 2],
    /// Physical pixels per logical pixel.
    pub scale: f64,
    /// Left, top, right and bottom insets in physical pixels.
    pub insets: [u32; 4],
}

impl Viewport {
    pub fn content_origin(self) -> [u32; 2] {
        [self.insets[0], self.insets[1]]
    }

    pub fn content_size(self) -> [u32; 2] {
        let [left, top, right, bottom] = self.insets;
        [
            self.physical_size[0]
                .saturating_sub(left)
                .saturating_sub(right),
            self.physical_size[1]
                .saturating_sub(top)
                .saturating_sub(bottom),
        ]
    }
}

pub struct Update<'a> {
    pub viewport: Viewport,
    pub now: Instant,
    /// Arrival time of the earliest `KeyboardInput` event in `input`, if any.
    pub first_key_at: Option<Instant>,
    pub input: &'a [Input],
    pub window: WindowServices<'a>,
}

/// What should happen after an application update.
#[derive(Clone, Copy, Debug, Default)]
pub enum Schedule {
    #[default]
    Wait,
    UpdateAt(Instant),
    Redraw {
        deadline: Option<Instant>,
    },
    /// Close this window. Exits the event loop when it is the last open window.
    Close,
    /// Close all windows and exit the event loop.
    Exit,
}

/// Result of a redraw request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DrawStatus {
    #[default]
    Complete,
    /// Drawing finished and the application needs one immediate update before waiting
    /// (for example, to ask `HostedApp::advance` for the next deadline after presenting).
    Continue,
    /// The surface is temporarily busy. Retry on this deadline.
    RetryAt(Instant),
}

/// Keep a new window hidden until its first frame is drawn, so the system never paints it blank
/// first. Windows paints it white otherwise. A hidden window gets no redraw events there, so the
/// host draws it directly.
const SHOW_WITH_FIRST_FRAME: bool = cfg!(windows);
/// How long a new window may wait for its first frame before it is shown anyway.
const FIRST_FRAME_WAIT: std::time::Duration = std::time::Duration::from_millis(500);

/// Callbacks for a multi-window host. All callbacks run on the event-loop thread.
pub trait WindowApp {
    type Error: Error + 'static;

    /// Whether this app handles local documents opened by the OS.
    fn accepts_open_documents(&self) -> bool {
        false
    }

    /// Called on the event-loop thread after the initial window opens.
    fn open_documents(&mut self, _paths: Vec<PathBuf>) {}

    /// Called when a window has been created and its native surface is ready.
    fn window_opened(
        &mut self,
        id: HostWindowId,
        target: SurfaceTarget,
        window: &mut WindowServices<'_>,
        waker: Waker,
    ) -> Result<(), Self::Error>;

    /// Called when a [`WindowServices::open_window`] request fails to create a native window.
    fn window_open_failed(&mut self, _id: HostWindowId, _error: String) {}

    /// Called when a window has been closed and its native surface is gone.
    fn window_closed(&mut self, id: HostWindowId);

    /// Called before the loop sleeps, also when no window has anything to update.
    fn before_wait(&mut self) {}

    /// Release all surfaces tied to open windows when the platform suspends the app.
    fn suspend(&mut self);

    /// Advance application state for `id` and request drawing only when there is damage.
    fn update(&mut self, id: HostWindowId, update: Update<'_>) -> Result<Schedule, Self::Error>;

    /// Draw the current state for `id`. Call `before_present` immediately before presenting it.
    ///
    /// `exposed` is true when the window surface itself needs repainting (for example after an OS
    /// expose, un-occlusion, resize, or scale change), even if the application has no new damage.
    fn draw(
        &mut self,
        id: HostWindowId,
        viewport: Viewport,
        exposed: bool,
        window: &mut WindowServices<'_>,
        before_present: impl FnOnce(),
    ) -> Result<DrawStatus, Self::Error>;
}

#[derive(Debug, Error)]
pub enum WindowError<E: Error + 'static> {
    #[error("event loop failed: {0}")]
    EventLoop(#[from] EventLoopError),
    #[error("could not create window: {0}")]
    Create(#[from] OsError),
    #[error("window application failed: {0}")]
    App(#[source] E),
}

/// Starts the event loop on the calling thread.
pub fn run<A: WindowApp>(options: WindowOptions, app: A) -> Result<(), WindowError<A::Error>> {
    run_with_geometry(options, app, None)
}

/// Start the event loop with optional geometry persistence for the launch window.
pub fn run_with_geometry<A: WindowApp>(
    options: WindowOptions,
    app: A,
    geometry: Option<GeometryFile>,
) -> Result<(), WindowError<A::Error>> {
    let events = EventLoop::<LoopEvent>::with_user_event().build()?;
    let proxy = events.create_proxy();
    #[cfg(target_os = "macos")]
    let _documents = app
        .accepts_open_documents()
        .then(|| crate::open_documents::Registration::new(proxy.clone()));

    let waker = Waker::all(proxy.clone());
    let shared = SharedServices::new(
        &options.title,
        options.app_id.as_deref(),
        Waker::service(proxy.clone()),
    );
    let mut host = Host {
        initial_options: Some((options, geometry)),
        #[cfg(target_os = "macos")]
        pending_documents: Vec::new(),
        app,
        proxy,
        waker,
        shared,
        commands: WindowCommands::new(),
        windows: HashMap::new(),
        by_winit_id: HashMap::new(),
        order: Vec::new(),
        #[cfg(all(unix, not(target_os = "macos")))]
        focus_requests: Vec::new(),
        error: None,
    };
    events.run_app(&mut host)?;
    host.error.map_or(Ok(()), Err)
}

/// Process-lifetime host services shared across all open windows.
///
/// All workers inside start lazily on first use, so opening a window spawns none of them.
struct SharedServices {
    clipboard: Arc<ClipboardService>,
    urls: UrlOpener,
    notifications: NotificationService,
    color_scheme_watcher: ColorSchemeWatcher,
    drag_and_drop: crate::dnd::DragAndDrop,
    system_color_scheme: Option<ColorScheme>,
    portal_text_scale: f64,
}

impl SharedServices {
    fn new(app_name: &str, app_id: Option<&str>, waker: Waker) -> Self {
        Self {
            clipboard: Arc::new(ClipboardService::new(waker.clone())),
            urls: UrlOpener::new(waker.clone()),
            notifications: NotificationService::new(app_name, app_id, waker.clone()),
            color_scheme_watcher: ColorSchemeWatcher::start(waker),
            drag_and_drop: crate::dnd::DragAndDrop::new(),
            system_color_scheme: None,
            portal_text_scale: 1.0,
        }
    }
}

struct Host<A: WindowApp> {
    initial_options: Option<(WindowOptions, Option<GeometryFile>)>,
    #[cfg(target_os = "macos")]
    pending_documents: Vec<PathBuf>,
    app: A,
    proxy: EventLoopProxy<LoopEvent>,
    waker: Waker,
    shared: SharedServices,
    commands: WindowCommands,
    windows: HashMap<HostWindowId, OpenWindow>,
    by_winit_id: HashMap<WindowId, HostWindowId>,
    order: Vec<HostWindowId>,
    /// Activation tokens requested for [`Host::focus_window`], and the window each one focuses.
    #[cfg(all(unix, not(target_os = "macos")))]
    focus_requests: Vec<(winit::event_loop::AsyncRequestSerial, HostWindowId)>,
    error: Option<WindowError<A::Error>>,
}

/// How long a token issued for focusing one of our windows may take to reach the compositor.
#[cfg(all(unix, not(target_os = "macos")))]
const FOCUS_TOKEN_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(400);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RedrawState {
    None,
    App,
    Exposed,
}

impl RedrawState {
    fn is_pending(self) -> bool {
        self != Self::None
    }

    fn request_app(&mut self) {
        if *self == Self::None {
            *self = Self::App;
        }
    }

    fn mark_exposed(&mut self) {
        *self = Self::Exposed;
    }

    fn take_exposed(&mut self) -> bool {
        let prev = std::mem::replace(self, Self::None);
        // `None` means the OS delivered `RedrawRequested` without our requesting it (an expose).
        prev != Self::App
    }
}

struct OpenWindow {
    geometry: Option<GeometryFile>,
    id: HostWindowId,
    window: Arc<Window>,
    viewport: Viewport,
    titlebar: MacosTitlebar,
    services: WindowServiceState,
    accessibility: AccessibilityAdapter,
    dropped_files: DroppedFiles,
    translator: InputTranslator,
    input: Vec<Input>,
    first_key_at: Option<Instant>,
    motion: Option<Input>,
    deadline: Option<Instant>,
    retry: Option<Instant>,
    update_pending: bool,
    redraw: RedrawState,
    occluded: bool,
    /// Whether the window is on screen. See [`SHOW_WITH_FIRST_FRAME`].
    shown: bool,
    /// When a window still waiting for its first frame is shown anyway.
    show_by: Instant,
}

impl OpenWindow {
    fn new(
        id: HostWindowId,
        window: Arc<Window>,
        accessibility: AccessibilityAdapter,
        options: WindowOptions,
        known_system_scheme: Option<ColorScheme>,
        display: OwnedDisplayHandle,
    ) -> Self {
        let size = window.inner_size();
        let scale = valid_scale(window.scale_factor()).unwrap_or(1.0);
        let initial_color_scheme =
            known_system_scheme.or_else(|| initial_system_color_scheme(&window, options.theme));
        let services = WindowServiceState::new(
            options.title,
            options.theme,
            initial_color_scheme,
            window.has_focus(),
            display,
            options.macos_titlebar,
            options.transparent,
            options.window_padding,
        );
        Self {
            geometry: None,
            id,
            viewport: Viewport {
                physical_size: [size.width, size.height],
                scale,
                insets: combine_insets(
                    chrome::insets(&window, options.macos_titlebar, scale),
                    options.window_padding,
                    scale,
                ),
            },
            titlebar: options.macos_titlebar,
            dropped_files: DroppedFiles::default(),
            window,
            services,
            accessibility,
            translator: if cfg!(target_os = "macos") {
                InputTranslator::with_macos_option_as_alt(options.macos_option_as_alt)
            } else {
                InputTranslator::default()
            },
            input: Vec::new(),
            first_key_at: None,
            motion: None,
            deadline: None,
            retry: None,
            update_pending: true,
            redraw: RedrawState::App,
            occluded: false,
            shown: !SHOW_WITH_FIRST_FRAME,
            show_by: Instant::now() + FIRST_FRAME_WAIT,
        }
    }

    fn services<'a>(
        &'a mut self,
        shared: &'a SharedServices,
        commands: &'a mut WindowCommands,
    ) -> WindowServices<'a> {
        WindowServices::new(
            &self.window,
            &mut self.services,
            &mut self.accessibility,
            &shared.clipboard,
            &shared.urls,
            &shared.notifications,
            &shared.drag_and_drop,
            self.id,
            commands,
            self.viewport,
        )
    }

    fn set_viewport(&mut self, viewport: Viewport) {
        if self.viewport == viewport {
            return;
        }
        // A synchronous size request (e.g. first-frame cell fitting on Wayland)
        // can update the viewport without delivering a Resized event.
        if let Some(geometry) = &mut self.geometry {
            geometry.mark_changed();
        }
        let old_scale = self.viewport.scale;
        self.viewport = viewport;
        if old_scale.to_bits() != viewport.scale.to_bits() {
            self.translator.scale_changed(old_scale, viewport.scale);
        }
        self.services
            .sync_ime_caret(&self.window, viewport.content_origin(), true);
        self.update_pending = true;
        self.redraw.mark_exposed();
    }

    fn flush_coalesced(&mut self) {
        self.input.extend(self.motion.take());
        if let Some(files) = self.dropped_files.take() {
            self.input.push(Input::DragAndDrop(DndInput::Files(files)));
        }
    }

    fn enqueue(&mut self, input: Input) {
        self.flush_coalesced();
        self.input.push(input);
    }

    fn can_draw(&self) -> bool {
        !self.occluded && !self.viewport.physical_size.contains(&0)
    }

    fn queue_event(&mut self, event: WindowEvent) {
        let input = match event {
            WindowEvent::KeyboardInput { event, .. } => {
                if event.state.is_pressed() && self.first_key_at.is_none() {
                    self.first_key_at = Some(Instant::now());
                }
                Some(self.translator.key(&KeyReport::from(&event)))
            }
            WindowEvent::Ime(Ime::Commit(text)) => {
                (!text.is_empty()).then_some(Input::TextCommit(text))
            }
            WindowEvent::Ime(Ime::Preedit(text, cursor)) => Some(Input::Preedit { text, cursor }),
            // An input method that stops takes what it composed with it.
            WindowEvent::Ime(Ime::Disabled) => Some(Input::Preedit {
                text: String::new(),
                cursor: None,
            }),
            WindowEvent::ModifiersChanged(modifiers) => {
                self.translator
                    .modifiers_changed_at(modifiers.into(), Instant::now());
                None
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.motion = Some(self.translator.motion(position.into()));
                None
            }
            WindowEvent::CursorLeft { .. } => Some(self.translator.leave()),
            WindowEvent::Focused(focused) => {
                self.services.on_focus_changed(&self.window, focused);
                Some(self.translator.focus(focused))
            }
            WindowEvent::ThemeChanged(theme) => {
                let scheme = Some(ColorScheme::from(theme));
                self.services
                    .set_system_color_scheme(scheme)
                    .then_some(Input::ColorSchemeChanged(scheme))
            }
            // Only X11 still drops files through winit. Hovering tells nothing more than the drop.
            WindowEvent::DroppedFile(path) => {
                self.dropped_files.push(path);
                None
            }
            WindowEvent::Moved(_) => {
                if let Some(geometry) = &mut self.geometry {
                    geometry.mark_changed();
                }
                None
            }
            WindowEvent::CloseRequested => Some(Input::CloseRequested),
            WindowEvent::MouseInput { state, button, .. } => self.translator.button(button, state),
            WindowEvent::MouseWheel { delta, .. } => self.translator.scroll(delta.into()),
            _ => None,
        };
        if let Some(input) = input {
            self.enqueue(input);
        }
        if self.services.set_ime_defer_toggle(
            self.translator.has_active_gesture(),
            &self.window,
            self.viewport.content_origin(),
        ) {
            self.translator.note_ime_toggled(Instant::now());
        }
    }

    fn sync_viewport_from_window(&mut self) {
        let size = self.window.inner_size();
        let scale = valid_scale(self.window.scale_factor()).unwrap_or(self.viewport.scale);
        self.sync_viewport([size.width, size.height], scale);
        if let Some(geometry) = &mut self.geometry {
            geometry.observe_if_changed(&self.window);
        }
    }

    fn sync_viewport(&mut self, physical_size: [u32; 2], scale: f64) {
        self.set_viewport(Viewport {
            physical_size,
            scale,
            insets: combine_insets(
                chrome::insets(&self.window, self.titlebar, scale),
                self.services.window_padding(),
                scale,
            ),
        });
    }

    fn prepare<A: WindowApp>(
        &mut self,
        app: &mut A,
        shared: &SharedServices,
        commands: &mut WindowCommands,
    ) -> Result<PrepareOutcome, A::Error> {
        self.sync_viewport_from_window();
        self.flush_coalesced();
        let now = Instant::now();
        self.services.finish_activation(&self.window, now);
        if self.services.set_ime_defer_toggle(
            self.translator.has_active_gesture(),
            &self.window,
            self.viewport.content_origin(),
        ) {
            self.translator.note_ime_toggled(now);
        }
        let due = self.deadline.is_some_and(|deadline| deadline <= now);
        if !self.update_pending && !due && self.input.is_empty() {
            return Ok(PrepareOutcome::KeepOpen);
        }
        let schedule = app.update(
            self.id,
            Update {
                viewport: self.viewport,
                now,
                first_key_at: self.first_key_at.take(),
                input: &self.input,
                window: WindowServices::new(
                    &self.window,
                    &mut self.services,
                    &mut self.accessibility,
                    &shared.clipboard,
                    &shared.urls,
                    &shared.notifications,
                    &shared.drag_and_drop,
                    self.id,
                    commands,
                    self.viewport,
                ),
            },
        )?;
        self.sync_viewport_from_window();
        if self.services.take_ime_toggled() {
            self.translator.note_ime_toggled(Instant::now());
        }
        self.input.clear();
        self.update_pending = false;
        match schedule {
            Schedule::Wait => {
                self.deadline = None;
                Ok(PrepareOutcome::KeepOpen)
            }
            Schedule::UpdateAt(deadline) => {
                self.deadline = Some(deadline);
                Ok(PrepareOutcome::KeepOpen)
            }
            Schedule::Redraw { deadline } => {
                self.redraw.request_app();
                self.deadline = deadline;
                Ok(PrepareOutcome::KeepOpen)
            }
            Schedule::Close => {
                self.deadline = None;
                Ok(PrepareOutcome::CloseWindow)
            }
            Schedule::Exit => {
                self.deadline = None;
                Ok(PrepareOutcome::ExitApp)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PrepareOutcome {
    KeepOpen,
    CloseWindow,
    ExitApp,
}

impl<A: WindowApp> Host<A> {
    fn fail(&mut self, event_loop: &ActiveEventLoop, error: WindowError<A::Error>) {
        self.error = Some(error);
        event_loop.exit();
    }

    fn drain_shared_async_updates(&mut self) {
        let portal = self.shared.color_scheme_watcher.poll_updates();
        if let Some(update) = portal.color_scheme {
            self.shared.system_color_scheme = update.0;
            for window in self.windows.values_mut() {
                if window.services.set_system_color_scheme(update.0) {
                    window.enqueue(Input::ColorSchemeChanged(update.0));
                    window.update_pending = true;
                }
            }
        }
        if let Some(scale) = portal.text_scale
            && self.shared.portal_text_scale.to_bits() != scale.to_bits()
        {
            self.shared.portal_text_scale = scale;
            for window in self.windows.values_mut() {
                window.enqueue(Input::TextScaleChanged(scale));
                window.update_pending = true;
            }
        }
        for (id, input) in self.shared.drag_and_drop.drain() {
            if let Some(window) = self.windows.get_mut(&id) {
                if let DndInput::Event { event, .. } = &input
                    && event.event == tui_lipan::dnd::TerminalEvent::DragStarted
                {
                    window.translator.drag_started();
                }
                window.enqueue(Input::DragAndDrop(input));
                window.update_pending = true;
            }
        }
        let clipboard = self.shared.clipboard.drain_events();
        let urls = self.shared.urls.drain_events();
        let notifications = self.shared.notifications.drain_events();
        if clipboard.is_empty() && urls.is_empty() && notifications.is_empty() {
            return;
        }
        for window in self.windows.values_mut() {
            for event in &clipboard {
                window.enqueue(Input::Clipboard(event.clone()));
            }
            for event in &urls {
                window.enqueue(Input::UrlOpened(event.clone()));
            }
            for event in &notifications {
                window.enqueue(Input::Notification(event.clone()));
            }
            window.update_pending = true;
        }
    }

    fn create_window(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: HostWindowId,
        options: WindowOptions,
        geometry: Option<GeometryFile>,
    ) -> Result<(), WindowError<A::Error>> {
        #[cfg(all(unix, not(target_os = "macos")))]
        let mut options = options;
        let [width, height] = options.logical_size;
        let attributes = Window::default_attributes()
            .with_visible(false)
            .with_transparent(options.transparent)
            .with_title(&options.title)
            .with_inner_size(LogicalSize::new(width, height))
            .with_theme(options.theme.map(Into::into));
        let attributes = match options
            .at_pointer
            .then(|| crate::placement::at_pointer(event_loop, options.logical_size))
            .flatten()
        {
            Some(position) => attributes.with_position(position),
            None => attributes,
        };
        #[cfg(all(unix, not(target_os = "macos")))]
        let attributes = {
            use winit::platform::startup_notify::WindowAttributesExtStartupNotify;
            use winit::platform::wayland::WindowAttributesExtWayland;
            use winit::platform::x11::WindowAttributesExtX11;
            use winit::window::ActivationToken;
            let attributes = if let Some(app_id) = &options.app_id {
                let attributes = WindowAttributesExtWayland::with_name(attributes, app_id, app_id);
                WindowAttributesExtX11::with_name(attributes, app_id, app_id)
            } else {
                attributes
            };
            if let Some(token) = options.activation_token.take() {
                attributes.with_activation_token(ActivationToken::from_raw(token.into_string()))
            } else {
                attributes
            }
        };
        let attributes =
            chrome::attributes(attributes, options.macos_titlebar, options.icon.as_ref());
        let attributes = match &geometry {
            Some(file) => file.restore(event_loop, attributes),
            None => attributes,
        };
        let window = Arc::new(event_loop.create_window(attributes)?);
        self.shared.drag_and_drop.start(
            &event_loop.owned_display_handle(),
            Waker::service(self.proxy.clone()),
        );
        self.shared.drag_and_drop.open(id, &window);
        if self.windows.is_empty() {
            chrome::install_icon(options.icon.as_ref());
        }
        chrome::setup_window(&window, options.macos_titlebar);
        #[cfg(target_os = "macos")]
        {
            use winit::platform::macos::{OptionAsAlt, WindowExtMacOS};
            window.set_option_as_alt(match options.macos_option_as_alt {
                MacosOptionAsAlt::None => OptionAsAlt::None,
                MacosOptionAsAlt::Left => OptionAsAlt::OnlyLeft,
                MacosOptionAsAlt::Right => OptionAsAlt::OnlyRight,
                MacosOptionAsAlt::Both => OptionAsAlt::Both,
            });
        }
        let winit_id = window.id();
        let accessibility = AccessibilityAdapter::new(event_loop, &window, self.proxy.clone());
        if !SHOW_WITH_FIRST_FRAME {
            window.set_visible(true);
        }
        let target = SurfaceTarget(Arc::clone(&window));
        let mut open = OpenWindow::new(
            id,
            window,
            accessibility,
            options,
            self.shared.system_color_scheme,
            event_loop.owned_display_handle(),
        );
        if self.shared.portal_text_scale.to_bits() != 1.0_f64.to_bits() {
            open.enqueue(Input::TextScaleChanged(self.shared.portal_text_scale));
        }
        let waker = self.waker.for_window(id);
        let mut services = open.services(&self.shared, &mut self.commands);
        self.app
            .window_opened(id, target, &mut services, waker)
            .map_err(WindowError::App)?;
        open.geometry = geometry;
        open.sync_viewport_from_window();
        self.by_winit_id.insert(winit_id, id);
        self.windows.insert(id, open);
        self.order.push(id);
        Ok(())
    }

    /// Focus window `id`. On Wayland a window cannot take focus by itself: the focused window asks
    /// the compositor for an activation token, which [`Self::finish_focus`] spends on `id`. Without
    /// a focused window of ours to vouch for it, `id` only asks for attention.
    fn focus_window(&mut self, id: HostWindowId) {
        let Some(target) = self.windows.get(&id) else {
            return;
        };
        target.window.set_minimized(false);
        if target.window.has_focus() {
            return;
        }
        if !crate::activation::is_wayland(&target.window) {
            target.window.focus_window();
            return;
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            use winit::platform::startup_notify::WindowExtStartupNotify;

            let serial = self
                .windows
                .values()
                .find(|open| open.window.has_focus())
                .and_then(|source| source.window.request_activation_token().ok());
            if let Some(serial) = serial {
                self.focus_requests.push((serial, id));
                return;
            }
        }
        if let Some(target) = self.windows.get(&id) {
            target
                .window
                .request_user_attention(Some(winit::window::UserAttentionType::Informational));
        }
    }

    /// Spend the activation token the compositor issued for a pending [`Self::focus_window`].
    #[cfg(all(unix, not(target_os = "macos")))]
    fn finish_focus(
        &mut self,
        event_loop: &ActiveEventLoop,
        serial: winit::event_loop::AsyncRequestSerial,
        token: winit::window::ActivationToken,
    ) {
        let Some(index) = self
            .focus_requests
            .iter()
            .position(|(pending, _)| *pending == serial)
        else {
            return;
        };
        let (_, id) = self.focus_requests.swap_remove(index);
        if let Some(target) = self.windows.get(&id) {
            let token = tui_lipan::host::ActivationToken::new(token.into_raw());
            let deadline = Instant::now() + FOCUS_TOKEN_TIMEOUT;
            crate::activation::activate_wayland(
                &target.window,
                &event_loop.owned_display_handle(),
                token,
                deadline,
            );
        }
    }

    fn close_window(&mut self, id: HostWindowId, event_loop: &ActiveEventLoop) {
        let Some(open) = self.windows.remove(&id) else {
            return;
        };
        self.by_winit_id.remove(&open.window.id());
        self.order.retain(|existing| *existing != id);
        self.shared.drag_and_drop.close(id);
        self.app.window_closed(id);
        if let Some(geometry) = open.geometry {
            let _ = geometry.save();
        }
        if self.windows.is_empty() {
            event_loop.exit();
        }
    }

    fn process_commands(&mut self, event_loop: &ActiveEventLoop) -> bool {
        let mut opened_any = false;
        while !self.commands.is_empty() && !event_loop.exiting() {
            for command in self.commands.drain() {
                match command {
                    WindowCommand::Open { id, options } => {
                        match self.create_window(event_loop, id, options, None) {
                            Ok(()) => opened_any = true,
                            Err(WindowError::Create(err)) => {
                                self.app.window_open_failed(id, err.to_string());
                            }
                            Err(err) => {
                                self.fail(event_loop, err);
                                return opened_any;
                            }
                        }
                    }
                    WindowCommand::Focus(id) => self.focus_window(id),
                    WindowCommand::Close(id) => {
                        self.close_window(id, event_loop);
                    }
                }
            }
        }
        opened_any
    }

    /// Update window `host_id` and draw it. A window waiting for its first frame is shown once
    /// one is presented.
    fn redraw(&mut self, host_id: HostWindowId, event_loop: &ActiveEventLoop) {
        let mut presented = false;
        self.drain_shared_async_updates();
        if self.prepare_window(host_id, event_loop) || event_loop.exiting() {
            return;
        }
        let draw_result = if let Some(window) = self.windows.get_mut(&host_id)
            && window.can_draw()
        {
            let exposed = window.redraw.take_exposed();
            let viewport = window.viewport;
            let win_handle = Arc::clone(&window.window);
            let mut services = window.services(&self.shared, &mut self.commands);
            let status = self
                .app
                .draw(host_id, viewport, exposed, &mut services, || {
                    presented = true;
                    win_handle.pre_present_notify();
                });
            Some(status)
        } else {
            None
        };
        if let Some(result) = draw_result {
            match result {
                Ok(status) => {
                    if let Some(window) = self.windows.get_mut(&host_id) {
                        match status {
                            DrawStatus::Complete => window.retry = None,
                            DrawStatus::Continue => {
                                window.retry = None;
                                window.update_pending = true;
                            }
                            DrawStatus::RetryAt(deadline) => window.retry = Some(deadline),
                        }
                    }
                }
                Err(error) => {
                    self.fail(event_loop, WindowError::App(error));
                    return;
                }
            }
        }
        if presented
            && let Some(window) = self.windows.get_mut(&host_id)
            && !window.shown
        {
            window.shown = true;
            window.window.set_visible(true);
        }
    }

    fn prepare_window(&mut self, id: HostWindowId, event_loop: &ActiveEventLoop) -> bool {
        let outcome = {
            let Some(window) = self.windows.get_mut(&id) else {
                return false;
            };
            window.prepare(&mut self.app, &self.shared, &mut self.commands)
        };
        match outcome {
            Ok(PrepareOutcome::KeepOpen) => false,
            Ok(PrepareOutcome::CloseWindow) => {
                self.close_window(id, event_loop);
                true
            }
            Ok(PrepareOutcome::ExitApp) => {
                event_loop.exit();
                true
            }
            Err(error) => {
                self.fail(event_loop, WindowError::App(error));
                true
            }
        }
    }
}

impl<A: WindowApp> ApplicationHandler<LoopEvent> for Host<A> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.windows.is_empty()
            && let Some((options, geometry)) = self.initial_options.take()
        {
            let id = self.commands.alloc_id();
            if let Err(error) = self.create_window(event_loop, id, options, geometry) {
                self.fail(event_loop, error);
                return;
            }
            #[cfg(target_os = "macos")]
            if !self.pending_documents.is_empty() {
                self.app
                    .open_documents(std::mem::take(&mut self.pending_documents));
            }
            let _ = self.process_commands(event_loop);
        }
    }

    fn suspended(&mut self, event_loop: &ActiveEventLoop) {
        if !self.windows.is_empty() {
            self.app.suspend();
            self.windows.clear();
            self.by_winit_id.clear();
            self.order.clear();
        }
        event_loop.set_control_flow(ControlFlow::Wait);
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: LoopEvent) {
        match event {
            LoopEvent::Wake(Some(id)) => {
                if let Some(window) = self.windows.get_mut(&id) {
                    window.update_pending = true;
                }
            }
            LoopEvent::Wake(None) => {
                for window in self.windows.values_mut() {
                    window.update_pending = true;
                }
            }
            LoopEvent::ServiceReady => {
                self.drain_shared_async_updates();
                // A native drag's modal loop sends no `about_to_wait`: run the pass here.
                if self.shared.drag_and_drop.modal() {
                    self.about_to_wait(event_loop);
                }
            }
            #[cfg(all(unix, not(target_os = "macos")))]
            LoopEvent::EnableAccessibility => {
                for window in self.windows.values_mut() {
                    window.accessibility.activate_platform_adapter(
                        event_loop,
                        &window.window,
                        self.proxy.clone(),
                    );
                }
            }
            #[cfg(target_os = "macos")]
            LoopEvent::OpenDocuments(paths) => {
                if self.initial_options.is_some() {
                    self.pending_documents.extend(paths);
                } else {
                    self.app.open_documents(paths);
                }
            }
            LoopEvent::AccessKit(ak_event) => {
                let Some(&host_id) = self.by_winit_id.get(&ak_event.window_id) else {
                    return;
                };
                let Some(window) = self.windows.get_mut(&host_id) else {
                    return;
                };
                match ak_event.window_event {
                    AccessKitWindowEvent::InitialTreeRequested => {
                        window.accessibility.on_initial_tree_requested();
                        window.update_pending = true;
                    }
                    AccessKitWindowEvent::ActionRequested(request) => {
                        if let Some(action) = window.accessibility.translate_action(&request) {
                            window.enqueue(Input::SemanticAction(action));
                            window.update_pending = true;
                        }
                    }
                    AccessKitWindowEvent::AccessibilityDeactivated => {
                        window.accessibility.on_deactivated();
                    }
                }
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let Some(&host_id) = self.by_winit_id.get(&id) else {
            return;
        };
        if let Some(window) = self.windows.get_mut(&host_id) {
            window
                .accessibility
                .process_window_event(&window.window, &event);
        } else {
            return;
        }
        if let Some(report) = drag_pointer(&event) {
            self.shared.drag_and_drop.pointer(host_id, report);
        }
        // Where the platform leaves keys to the window during a drag, Esc ends it there.
        if let WindowEvent::KeyboardInput { event: key, .. } = &event
            && key.state.is_pressed()
            && key.logical_key == winit::keyboard::Key::Named(winit::keyboard::NamedKey::Escape)
            && self.shared.drag_and_drop.escape()
        {
            return;
        }
        match event {
            WindowEvent::Resized(size) => {
                if let Some(window) = self.windows.get_mut(&host_id) {
                    let scale =
                        valid_scale(window.window.scale_factor()).unwrap_or(window.viewport.scale);
                    window.sync_viewport([size.width, size.height], scale);
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if let Some(scale) = valid_scale(scale_factor)
                    && let Some(window) = self.windows.get_mut(&host_id)
                {
                    let size = window.window.inner_size();
                    window.sync_viewport([size.width, size.height], scale);
                }
            }
            WindowEvent::Occluded(value) => {
                if let Some(window) = self.windows.get_mut(&host_id) {
                    window.occluded = value;
                    if !value {
                        window.redraw.mark_exposed();
                    }
                }
            }
            WindowEvent::RedrawRequested => {
                self.redraw(host_id, event_loop);
                let _ = self.process_commands(event_loop);
            }
            WindowEvent::Destroyed => {
                self.close_window(host_id, event_loop);
            }
            #[cfg(all(unix, not(target_os = "macos")))]
            WindowEvent::ActivationTokenDone { serial, token } => {
                self.finish_focus(event_loop, serial, token);
            }
            input => {
                if let Some(window) = self.windows.get_mut(&host_id) {
                    window.queue_event(input);
                }
            }
        }
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        // An app-wide quit can bypass individual window close requests.
        for window in self.windows.values() {
            if let Some(geometry) = &window.geometry {
                let _ = geometry.save();
            }
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.windows.is_empty() || event_loop.exiting() {
            return;
        }
        self.drain_shared_async_updates();
        self.app.before_wait();

        // Loop once more if a command opened a new window so it gets its initial prepare & redraw
        // right away in this pass.
        loop {
            let ids = self.order.clone();
            for id in ids {
                if event_loop.exiting() {
                    return;
                }
                let _ = self.prepare_window(id, event_loop);
            }
            if event_loop.exiting() {
                return;
            }
            if !self.process_commands(event_loop) {
                break;
            }
        }

        if self.windows.is_empty() || event_loop.exiting() {
            return;
        }

        let now = Instant::now();
        let mut min_deadline: Option<Instant> = None;
        let mut first_frames = Vec::new();
        for id in &self.order {
            let Some(window) = self.windows.get_mut(id) else {
                continue;
            };
            let retry = window
                .retry
                .filter(|retry| window.can_draw() && *retry > now);
            if window.retry.is_some() && retry.is_none() {
                window.redraw.request_app();
            }
            window.retry = retry;
            if !window.shown && now >= window.show_by {
                // Its first frame is late: show the window rather than nothing.
                window.shown = true;
                window.window.set_visible(true);
            }
            if window.redraw.is_pending() && window.can_draw() {
                if window.shown {
                    window.window.request_redraw();
                } else {
                    first_frames.push(*id);
                }
            }
            let window_deadline = window
                .deadline
                .into_iter()
                .chain(window.retry)
                .chain((!window.shown).then_some(window.show_by))
                .chain(window.services.activation.deadline())
                .min();
            min_deadline = match (min_deadline, window_deadline) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
        }
        // A hidden window gets no redraw events on Windows: draw its first frame here.
        for id in first_frames {
            self.redraw(id, event_loop);
            let _ = self.process_commands(event_loop);
        }
        event_loop.set_control_flow(min_deadline.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }
}

fn valid_scale(scale: f64) -> Option<f64> {
    (scale.is_finite() && scale > 0.0).then_some(scale)
}

#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn logical_padding_to_physical(logical: u16, scale: f64) -> u32 {
    if logical == 0 || !scale.is_finite() || scale <= 0.0 {
        return 0;
    }
    (f64::from(logical) * scale)
        .round()
        .clamp(0.0, f64::from(u32::MAX)) as u32
}

/// Combines native chrome insets with logical-pixel window padding `[horizontal, vertical]`.
///
/// The top inset adds padding below the chrome title bar so native controls (such as macOS traffic
/// lights) are never overlapped. Left, right, and bottom take the maximum of chrome clearance
/// (e.g. rounded window corners) and user padding.
pub(crate) fn combine_insets(chrome: [u32; 4], padding: [u16; 2], scale: f64) -> [u32; 4] {
    let pad_x = logical_padding_to_physical(padding[0], scale);
    let pad_y = logical_padding_to_physical(padding[1], scale);
    [
        chrome[0].max(pad_x),
        chrome[1].saturating_add(pad_y),
        chrome[2].max(pad_x),
        chrome[3].max(pad_y),
    ]
}

#[cfg(all(unix, not(target_os = "macos")))]
fn initial_system_color_scheme(
    _window: &Window,
    _override: Option<ColorScheme>,
) -> Option<ColorScheme> {
    // winit's `Window::theme()` returns `None` on X11 and only echoes overrides on Wayland;
    // the XDG Desktop Portal watcher delivers the system color scheme asynchronously.
    None
}

#[cfg(not(all(unix, not(target_os = "macos"))))]
fn initial_system_color_scheme(
    window: &Window,
    theme_override: Option<ColorScheme>,
) -> Option<ColorScheme> {
    if theme_override.is_some() {
        None
    } else {
        window.theme().map(ColorScheme::from)
    }
}

/// What a window event means for drag gestures: the primary button and where the pointer is.
fn drag_pointer(event: &WindowEvent) -> Option<crate::dnd::PointerReport> {
    use crate::dnd::PointerReport;
    match event {
        WindowEvent::CursorMoved { position, .. } => {
            Some(PointerReport::Moved(crate::input::Pointer {
                x: position.x,
                y: position.y,
            }))
        }
        WindowEvent::MouseInput {
            state,
            button: winit::event::MouseButton::Left,
            ..
        } => Some(if state.is_pressed() {
            PointerReport::Pressed
        } else {
            PointerReport::Released
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{Viewport, combine_insets};

    #[test]
    fn combine_insets_scales_padding_and_preserves_chrome_insets() {
        assert_eq!(combine_insets([0, 0, 0, 0], [0, 0], 1.0), [0, 0, 0, 0]);
        assert_eq!(
            combine_insets([0, 0, 0, 0], [16, 12], 1.0),
            [16, 12, 16, 12]
        );
        assert_eq!(
            combine_insets([0, 0, 0, 0], [16, 12], 1.5),
            [24, 18, 24, 18]
        );

        // macOS themed titlebar reserves top for traffic lights and 8pt edges for rounded corners.
        let macos_chrome = [16, 56, 16, 16];
        assert_eq!(combine_insets(macos_chrome, [0, 0], 2.0), [16, 56, 16, 16]);
        assert_eq!(combine_insets(macos_chrome, [4, 4], 2.0), [16, 64, 16, 16]);
        assert_eq!(
            combine_insets(macos_chrome, [16, 12], 2.0),
            [32, 80, 32, 24]
        );

        let viewport = Viewport {
            physical_size: [768, 516],
            scale: 1.5,
            insets: combine_insets([0, 0, 0, 0], [16, 12], 1.5),
        };
        assert_eq!(viewport.content_origin(), [24, 18]);
        assert_eq!(viewport.content_size(), [720, 480]);
    }
}
