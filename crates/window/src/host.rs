use std::error::Error;
use std::sync::Arc;
use std::time::Instant;

use accesskit_winit::{Event as AccessKitEvent, WindowEvent as AccessKitWindowEvent};
use thiserror::Error;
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
use crate::clipboard::ClipboardService;
use crate::color_scheme::ColorSchemeWatcher;
use crate::drag_drop::DragDropBatcher;
use crate::input::{Input, InputTranslator, KeyReport};
use crate::notification::NotificationService;
use crate::services::{ColorScheme, WindowServiceState, WindowServices};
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
    Wake,
    AccessKit(AccessKitEvent),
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
pub struct Waker(EventLoopProxy<LoopEvent>);

impl Waker {
    /// Returns false once the event loop has closed.
    pub fn wake(&self) -> bool {
        self.0.send_event(LoopEvent::Wake).is_ok()
    }
}

#[derive(Clone, Debug)]
pub struct WindowOptions {
    /// A compositor token to use when creating the first window.
    pub activation_token: Option<tui_lipan::host::ActivationToken>,
    /// Application ID used by Wayland and as the X11 window class.
    pub app_id: Option<String>,
    pub title: String,
    /// Initial width and height in logical pixels.
    pub logical_size: [f64; 2],
    /// Optional window-chrome theme override (`None` follows the system theme).
    pub theme: Option<ColorScheme>,
    /// Request a compositor-alpha transparent window surface (Wayland / composited X11).
    pub transparent: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport {
    /// Current width and height in physical pixels.
    pub physical_size: [u32; 2],
    /// Physical pixels per logical pixel.
    pub scale: f64,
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

/// Callbacks for a one-window host. All callbacks run on the event-loop thread.
pub trait WindowApp {
    type Error: Error + 'static;

    fn resume(
        &mut self,
        target: SurfaceTarget,
        window: &mut WindowServices<'_>,
        waker: Waker,
    ) -> Result<(), Self::Error>;

    /// Release any surface tied to the old window.
    fn suspend(&mut self);

    /// Advance application state and request drawing only when there is damage.
    fn update(&mut self, update: Update<'_>) -> Result<Schedule, Self::Error>;

    /// Draw the current state. Call `before_present` immediately before presenting it.
    ///
    /// `exposed` is true when the window surface itself needs repainting (for example after an OS
    /// expose, un-occlusion, resize, or scale change), even if the application has no new damage.
    fn draw(
        &mut self,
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
    let events = EventLoop::<LoopEvent>::with_user_event().build()?;
    let proxy = events.create_proxy();
    let waker = Waker(proxy.clone());
    let shared = SharedServices::new(&options.title, waker.clone());
    let mut host = Host {
        options,
        app,
        proxy,
        waker,
        shared,
        window: None,
        error: None,
    };
    events.run_app(&mut host)?;
    host.error.map_or(Ok(()), Err)
}

/// Process-lifetime host services that survive window suspend/resume cycles.
///
/// All workers inside start lazily on first use, so opening a window spawns none of them.
struct SharedServices {
    clipboard: Arc<ClipboardService>,
    urls: UrlOpener,
    notifications: NotificationService,
}

impl SharedServices {
    fn new(app_name: &str, waker: Waker) -> Self {
        Self {
            clipboard: Arc::new(ClipboardService::new(waker.clone())),
            urls: UrlOpener::new(waker.clone()),
            notifications: NotificationService::new(app_name, waker),
        }
    }
}

struct Host<A: WindowApp> {
    options: WindowOptions,
    app: A,
    proxy: EventLoopProxy<LoopEvent>,
    waker: Waker,
    shared: SharedServices,
    window: Option<OpenWindow>,
    error: Option<WindowError<A::Error>>,
}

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
    window: Arc<Window>,
    viewport: Viewport,
    services: WindowServiceState,
    accessibility: AccessibilityAdapter,
    color_scheme_watcher: ColorSchemeWatcher,
    drag_drop: DragDropBatcher,
    translator: InputTranslator,
    input: Vec<Input>,
    first_key_at: Option<Instant>,
    motion: Option<Input>,
    deadline: Option<Instant>,
    retry: Option<Instant>,
    update_pending: bool,
    redraw: RedrawState,
    occluded: bool,
}

impl OpenWindow {
    fn new(
        window: Arc<Window>,
        accessibility: AccessibilityAdapter,
        options: &WindowOptions,
        waker: Waker,
        display: OwnedDisplayHandle,
    ) -> Self {
        let size = window.inner_size();
        let scale = valid_scale(window.scale_factor()).unwrap_or(1.0);
        let initial_color_scheme = initial_system_color_scheme(&window, options.theme);
        let services = WindowServiceState::new(
            options.title.clone(),
            options.theme,
            initial_color_scheme,
            window.has_focus(),
            display,
        );
        Self {
            viewport: Viewport {
                physical_size: [size.width, size.height],
                scale,
            },
            color_scheme_watcher: ColorSchemeWatcher::start(waker),
            drag_drop: DragDropBatcher::default(),
            window,
            services,
            accessibility,
            translator: InputTranslator::default(),
            input: Vec::new(),
            first_key_at: None,
            motion: None,
            deadline: None,
            retry: None,
            update_pending: true,
            redraw: RedrawState::App,
            occluded: false,
        }
    }

    fn services<'a>(&'a mut self, shared: &'a SharedServices) -> WindowServices<'a> {
        WindowServices::new(
            &self.window,
            &mut self.services,
            &mut self.accessibility,
            &shared.clipboard,
            &shared.urls,
            &shared.notifications,
            self.viewport,
        )
    }

    fn set_viewport(&mut self, viewport: Viewport) {
        if self.viewport == viewport {
            return;
        }
        let old_scale = self.viewport.scale;
        self.viewport = viewport;
        if old_scale.to_bits() != viewport.scale.to_bits() {
            self.translator.scale_changed(old_scale, viewport.scale);
            self.services.on_scale_changed(&self.window);
        }
        self.update_pending = true;
        self.redraw.mark_exposed();
    }

    fn drain_async_updates(&mut self, shared: &SharedServices) {
        if let Some(update) = self.color_scheme_watcher.poll_latest()
            && self.services.set_system_color_scheme(update.0)
        {
            self.enqueue(Input::ColorSchemeChanged(update.0));
        }
        for event in shared.clipboard.drain_events() {
            self.enqueue(Input::Clipboard(event));
        }
        for event in shared.urls.drain_events() {
            self.enqueue(Input::UrlOpened(event));
        }
        for event in shared.notifications.drain_events() {
            self.enqueue(Input::Notification(event));
        }
    }

    fn flush_coalesced(&mut self) {
        self.input.extend(self.motion.take());
        if let Some(drag_drop) = self.drag_drop.flush() {
            self.input.push(Input::DragDrop(drag_drop));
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
                self.translator.modifiers_changed(modifiers.into());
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
            WindowEvent::HoveredFile(path) => {
                if let Some(flushed) = self.drag_drop.hovered(path) {
                    self.input.extend(self.motion.take());
                    self.input.push(Input::DragDrop(flushed));
                }
                None
            }
            WindowEvent::DroppedFile(path) => {
                if let Some(flushed) = self.drag_drop.dropped(path) {
                    self.input.extend(self.motion.take());
                    self.input.push(Input::DragDrop(flushed));
                }
                None
            }
            WindowEvent::HoveredFileCancelled => {
                let (flushed, cancelled) = self.drag_drop.cancelled();
                if flushed.is_some() || cancelled.is_some() {
                    self.input.extend(self.motion.take());
                }
                if let Some(flushed) = flushed {
                    self.input.push(Input::DragDrop(flushed));
                }
                cancelled.map(Input::DragDrop)
            }
            WindowEvent::CloseRequested => Some(Input::CloseRequested),
            WindowEvent::MouseInput { state, button, .. } => self.translator.button(button, state),
            WindowEvent::MouseWheel { delta, .. } => self.translator.scroll(delta.into()),
            _ => None,
        };
        if let Some(input) = input {
            self.enqueue(input);
        }
    }

    fn sync_viewport_from_window(&mut self) {
        let size = self.window.inner_size();
        let scale = valid_scale(self.window.scale_factor()).unwrap_or(self.viewport.scale);
        self.set_viewport(Viewport {
            physical_size: [size.width, size.height],
            scale,
        });
    }

    fn prepare<A: WindowApp>(
        &mut self,
        app: &mut A,
        shared: &SharedServices,
        event_loop: &ActiveEventLoop,
    ) -> Result<(), A::Error> {
        self.sync_viewport_from_window();
        self.drain_async_updates(shared);
        self.flush_coalesced();
        let now = Instant::now();
        self.services.finish_activation(&self.window, now);
        let due = self.deadline.is_some_and(|deadline| deadline <= now);
        if !self.update_pending && !due && self.input.is_empty() {
            return Ok(());
        }
        let schedule = app.update(Update {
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
                self.viewport,
            ),
        })?;
        self.input.clear();
        self.update_pending = false;
        self.deadline = match schedule {
            Schedule::Wait => None,
            Schedule::UpdateAt(deadline) => Some(deadline),
            Schedule::Redraw { deadline } => {
                self.redraw.request_app();
                deadline
            }
            Schedule::Exit => {
                event_loop.exit();
                None
            }
        };
        Ok(())
    }
}

impl<A: WindowApp> Host<A> {
    fn fail(&mut self, event_loop: &ActiveEventLoop, error: WindowError<A::Error>) {
        self.error = Some(error);
        event_loop.exit();
    }

    fn open_window(
        &mut self,
        event_loop: &ActiveEventLoop,
    ) -> Result<OpenWindow, WindowError<A::Error>> {
        let [width, height] = self.options.logical_size;
        let attributes = Window::default_attributes()
            .with_visible(false)
            .with_transparent(self.options.transparent)
            .with_title(&self.options.title)
            .with_inner_size(LogicalSize::new(width, height))
            .with_theme(self.options.theme.map(Into::into));
        #[cfg(all(unix, not(target_os = "macos")))]
        let attributes = {
            use winit::platform::startup_notify::WindowAttributesExtStartupNotify;
            use winit::platform::wayland::WindowAttributesExtWayland;
            use winit::platform::x11::WindowAttributesExtX11;
            use winit::window::ActivationToken;
            let attributes = if let Some(id) = &self.options.app_id {
                let attributes = WindowAttributesExtWayland::with_name(attributes, id, id);
                WindowAttributesExtX11::with_name(attributes, id, id)
            } else {
                attributes
            };
            if let Some(token) = self.options.activation_token.take() {
                attributes.with_activation_token(ActivationToken::from_raw(token.into_string()))
            } else {
                attributes
            }
        };
        let window = Arc::new(event_loop.create_window(attributes)?);
        let accessibility = AccessibilityAdapter::new(event_loop, &window, self.proxy.clone());
        window.set_visible(true);
        let target = SurfaceTarget(Arc::clone(&window));
        let mut open = OpenWindow::new(
            window,
            accessibility,
            &self.options,
            self.waker.clone(),
            event_loop.owned_display_handle(),
        );
        self.app
            .resume(target, &mut open.services(&self.shared), self.waker.clone())
            .map_err(WindowError::App)?;
        Ok(open)
    }
}

impl<A: WindowApp> ApplicationHandler<LoopEvent> for Host<A> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_none() {
            match self.open_window(event_loop) {
                Ok(window) => self.window = Some(window),
                Err(error) => self.fail(event_loop, error),
            }
        }
    }

    fn suspended(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            self.app.suspend();
            self.window = None;
        }
        event_loop.set_control_flow(ControlFlow::Wait);
    }

    fn user_event(
        &mut self,
        #[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(unused_variables))]
        event_loop: &ActiveEventLoop,
        event: LoopEvent,
    ) {
        let Some(window) = &mut self.window else {
            return;
        };
        match event {
            LoopEvent::Wake => {
                window.drain_async_updates(&self.shared);
                window.update_pending = true;
            }
            #[cfg(all(unix, not(target_os = "macos")))]
            LoopEvent::EnableAccessibility => {
                window.accessibility.activate_platform_adapter(
                    event_loop,
                    &window.window,
                    self.proxy.clone(),
                );
            }
            LoopEvent::AccessKit(ak_event) if ak_event.window_id == window.window.id() => {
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
            LoopEvent::AccessKit(_) => {}
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let Some(window) = self
            .window
            .as_mut()
            .filter(|window| window.window.id() == id)
        else {
            return;
        };
        window
            .accessibility
            .process_window_event(&window.window, &event);
        match event {
            WindowEvent::Resized(size) => {
                let scale =
                    valid_scale(window.window.scale_factor()).unwrap_or(window.viewport.scale);
                window.set_viewport(Viewport {
                    physical_size: [size.width, size.height],
                    scale,
                });
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if let Some(scale) = valid_scale(scale_factor) {
                    let size = window.window.inner_size();
                    window.set_viewport(Viewport {
                        physical_size: [size.width, size.height],
                        scale,
                    });
                }
            }
            WindowEvent::Occluded(value) => {
                window.occluded = value;
                if !value {
                    window.redraw.mark_exposed();
                }
            }
            WindowEvent::RedrawRequested => {
                if let Err(error) = draw(&mut self.app, window, &self.shared, event_loop) {
                    self.fail(event_loop, WindowError::App(error));
                }
            }
            WindowEvent::Destroyed => event_loop.exit(),
            input => window.queue_event(input),
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let Some(window) = &mut self.window else {
            return;
        };
        if let Err(error) = window.prepare(&mut self.app, &self.shared, event_loop) {
            self.fail(event_loop, WindowError::App(error));
            return;
        }
        if event_loop.exiting() {
            return;
        }
        let retry = window
            .retry
            .filter(|retry| window.can_draw() && *retry > Instant::now());
        if window.retry.is_some() && retry.is_none() {
            window.redraw.request_app();
        }
        window.retry = retry;
        if window.redraw.is_pending() && window.can_draw() {
            window.window.request_redraw();
        }
        let deadline = window
            .deadline
            .into_iter()
            .chain(window.retry)
            .chain(window.services.activation.deadline())
            .min();
        event_loop.set_control_flow(deadline.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }
}

fn draw<A: WindowApp>(
    app: &mut A,
    window: &mut OpenWindow,
    shared: &SharedServices,
    event_loop: &ActiveEventLoop,
) -> Result<(), A::Error> {
    window.prepare(app, shared, event_loop)?;
    if window.can_draw() && !event_loop.exiting() {
        let exposed = window.redraw.take_exposed();
        let viewport = window.viewport;
        let win_handle = Arc::clone(&window.window);
        let status = {
            let mut services = window.services(shared);
            app.draw(viewport, exposed, &mut services, || {
                win_handle.pre_present_notify();
            })?
        };
        match status {
            DrawStatus::Complete => window.retry = None,
            DrawStatus::Continue => {
                window.retry = None;
                window.update_pending = true;
            }
            DrawStatus::RetryAt(deadline) => window.retry = Some(deadline),
        }
    }
    Ok(())
}

fn valid_scale(scale: f64) -> Option<f64> {
    (scale.is_finite() && scale > 0.0).then_some(scale)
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
