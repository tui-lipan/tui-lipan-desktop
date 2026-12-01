use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use thiserror::Error;
use tui_lipan::App;
use tui_lipan::core::component::Component;
use tui_lipan::host::{
    HostEvent, HostProfile, HostedApp, PixelSize as HostPixelSize, PresentOutcome, Wait,
};
use tui_lipan_desktop_render::{AdapterChoice, Outcome, RenderError, Renderer, Skip};
use tui_lipan_desktop_text::{FontConfig, FontError, Fonts, PixelSize, ScaleFactor};
use tui_lipan_desktop_window::{
    self as window, ColorScheme, DrawStatus, Input, Schedule, SurfaceTarget, Update, Viewport,
    Waker, WindowApp, WindowError, WindowOptions, WindowServices,
};

use crate::input::{InputAdapter, grid_for_pixels, host_resize};
use crate::palette::Palette;
use crate::scene::FrameScene;
use crate::services::{ServiceBridge, to_host_color_scheme};

/// Environment variable specifying a PNG path for capturing a running window's first presented
/// frame.
pub const CAPTURE_ENV: &str = "TUI_LIPAN_DESKTOP_CAPTURE";

/// Environment variable requesting a clean exit right after writing [`CAPTURE_ENV`].
pub const CAPTURE_EXIT_ENV: &str = "TUI_LIPAN_DESKTOP_CAPTURE_EXIT";

/// Environment variable setting an optional settle delay in milliseconds before writing
/// [`CAPTURE_ENV`] (useful on tiling/Wayland compositors that deliver final size or fractional
/// scale immediately after initial map).
pub const CAPTURE_DELAY_ENV: &str = "TUI_LIPAN_DESKTOP_CAPTURE_DELAY_MS";

const METRICS_ENV: &str = "TUI_LIPAN_DESKTOP_METRICS";
const BUSY_RETRY_DELAY: Duration = Duration::from_millis(16);
const LOSS_RECOVERY_DELAY: Duration = Duration::from_millis(50);
const MAX_LOSS_RECOVERIES: u8 = 5;

/// Errors returned by [`run`], [`run_with_props`], [`render_offscreen`], and
/// [`render_offscreen_with_props`].
#[derive(Debug, Error)]
pub enum DesktopError {
    #[error("font initialization failed: {0}")]
    Font(#[from] FontError),
    #[error("requested font family is unavailable: {0}")]
    MissingFontFamily(String),
    #[error("application error: {0}")]
    App(#[from] tui_lipan::Error),
    #[error("renderer error: {0}")]
    Render(#[from] RenderError),
    #[error("event loop error: {0}")]
    EventLoop(String),
    #[error("window creation failed: {0}")]
    CreateWindow(String),
    #[error("capture I/O failed: {0}")]
    Capture(#[from] io::Error),
}

/// Initial window size specification.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WindowSize {
    /// Size the window to fit `(columns, rows)` at the configured font's cell metrics.
    Cells { columns: u16, rows: u16 },
    /// Explicit initial content size in logical pixels.
    Logical { width: f64, height: f64 },
}

impl Default for WindowSize {
    fn default() -> Self {
        Self::Cells {
            columns: 100,
            rows: 32,
        }
    }
}

/// Palette policy used to resolve symbolic terminal colors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThemePalette {
    /// Switch between `light` and `dark` palettes as the active color scheme changes.
    Adaptive { light: Palette, dark: Palette },
    /// Always use one fixed palette regardless of system color scheme.
    Fixed(Palette),
}

impl Default for ThemePalette {
    fn default() -> Self {
        Self::Adaptive {
            light: Palette::light(),
            dark: Palette::dark(),
        }
    }
}

impl ThemePalette {
    fn resolve(&self, scheme: Option<ColorScheme>) -> Palette {
        match self {
            Self::Fixed(palette) => palette.clone(),
            Self::Adaptive { light, dark } => match scheme {
                Some(ColorScheme::Light) => light.clone(),
                Some(ColorScheme::Dark) | None => dark.clone(),
            },
        }
    }
}

/// Captures a running window's presented frame to a PNG file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureOptions {
    pub path: PathBuf,
    /// Exit the window cleanly once the capture has been written.
    pub exit_after_capture: bool,
    /// Optional delay after the first presented frame (reset on resize/scale) before saving.
    pub delay: Duration,
}

impl CaptureOptions {
    /// Reads capture settings from `TUI_LIPAN_DESKTOP_CAPTURE`,
    /// `TUI_LIPAN_DESKTOP_CAPTURE_EXIT`, and `TUI_LIPAN_DESKTOP_CAPTURE_DELAY_MS`.
    pub fn from_env() -> Option<Self> {
        let path = env::var_os(CAPTURE_ENV).filter(|v| !v.is_empty())?;
        let exit_after_capture = env::var(CAPTURE_EXIT_ENV).is_ok_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes"
            )
        });
        let delay = env::var(CAPTURE_DELAY_ENV)
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .map_or(Duration::ZERO, Duration::from_millis);
        Some(Self {
            path: PathBuf::from(path),
            exit_after_capture,
            delay,
        })
    }
}

/// Configuration for running a `tui-lipan` application in a native window.
#[derive(Clone, Debug)]
pub struct DesktopOptions {
    pub title: String,
    pub size: WindowSize,
    pub font: FontConfig,
    pub palette: ThemePalette,
    /// Optional window-chrome and color-scheme override (`None` follows the system).
    pub theme: Option<ColorScheme>,
    /// Optional live-window PNG capture. Defaults to [`CaptureOptions::from_env`].
    pub capture: Option<CaptureOptions>,
    /// Reject missing explicitly-configured font families instead of falling back.
    pub strict_fonts: bool,
}

impl Default for DesktopOptions {
    fn default() -> Self {
        Self {
            title: String::from("tui-lipan"),
            size: WindowSize::default(),
            font: FontConfig::default(),
            palette: ThemePalette::default(),
            theme: None,
            capture: CaptureOptions::from_env(),
            strict_fonts: false,
        }
    }
}

impl DesktopOptions {
    #[must_use]
    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    #[must_use]
    pub fn with_cells(mut self, columns: u16, rows: u16) -> Self {
        self.size = WindowSize::Cells { columns, rows };
        self
    }

    #[must_use]
    pub fn with_logical_size(mut self, width: f64, height: f64) -> Self {
        self.size = WindowSize::Logical { width, height };
        self
    }

    #[must_use]
    pub fn with_font(mut self, font: FontConfig) -> Self {
        self.font = font;
        self
    }

    #[must_use]
    pub fn with_palette(mut self, palette: Palette) -> Self {
        self.palette = ThemePalette::Fixed(palette);
        self
    }

    #[must_use]
    pub fn with_theme(mut self, theme: ColorScheme) -> Self {
        self.theme = Some(theme);
        self
    }

    #[must_use]
    pub fn with_capture(mut self, capture: CaptureOptions) -> Self {
        self.capture = Some(capture);
        self
    }
}

/// Configuration for headless offscreen rendering without opening a window.
#[derive(Clone, Debug)]
pub struct OffscreenOptions {
    pub columns: u16,
    pub rows: u16,
    pub scale: ScaleFactor,
    pub font: FontConfig,
    pub palette: Palette,
    pub color_scheme: Option<ColorScheme>,
    pub strict_fonts: bool,
}

impl Default for OffscreenOptions {
    fn default() -> Self {
        Self {
            columns: 100,
            rows: 32,
            scale: ScaleFactor(1.0),
            font: FontConfig::default(),
            palette: Palette::default(),
            color_scheme: Some(ColorScheme::Dark),
            strict_fonts: false,
        }
    }
}

/// Runs a `tui-lipan` component in a native window with default properties.
pub fn run<C>(app: App, component: C, options: DesktopOptions) -> Result<(), DesktopError>
where
    C: Component + 'static,
    C::Properties: Default + 'static,
{
    run_with_props(app, component, C::Properties::default(), options)
}

/// Runs a `tui-lipan` component in a native window with explicit properties.
pub fn run_with_props<C>(
    app: App,
    component: C,
    props: C::Properties,
    options: DesktopOptions,
) -> Result<(), DesktopError>
where
    C: Component + 'static,
    C::Properties: 'static,
{
    let started_at = Instant::now();
    let initial_scale = ScaleFactor(1.0);
    let fonts = build_fonts(&options.font, initial_scale, options.strict_fonts)?;
    let logical_size = match options.size {
        WindowSize::Logical { width, height } => [width.max(1.0), height.max(1.0)],
        WindowSize::Cells { columns, rows } => {
            let cell = fonts.metrics().cell;
            [
                f64::from(u32::from(columns.max(1)).saturating_mul(cell.width)),
                f64::from(u32::from(rows.max(1)).saturating_mul(cell.height)),
            ]
        }
    };

    let initial_palette = options.palette.resolve(options.theme);
    let window_options = WindowOptions {
        title: options.title.clone(),
        logical_size,
        theme: options.theme,
    };
    let desktop_app = DesktopApp {
        pending_init: Some(PendingInit {
            app,
            component,
            props,
        }),
        hosted: None,
        bridge: None,
        scene: FrameScene::new(fonts, initial_palette),
        scale: initial_scale,
        grid: [0, 0],
        cell_pixels: [0, 0],
        surface: SurfaceState::Suspended,
        input: InputAdapter::default(),
        options,
        system_color_scheme: None,
        frame_ready: false,
        last_presented_gen: None,
        loss_recoveries: 0,
        capture_done: false,
        capture_deadline: None,
        capture_exit_pending: false,
        metrics: MetricsLog::from_env(started_at),
        pending_key_at: None,
    };

    window::run(window_options, desktop_app).map_err(|err| match err {
        WindowError::EventLoop(err) => DesktopError::EventLoop(err.to_string()),
        WindowError::Create(err) => DesktopError::CreateWindow(err.to_string()),
        WindowError::App(err) => err,
    })
}

/// Renders the initial frame of a `tui-lipan` component offscreen to PNG bytes.
pub fn render_offscreen<C>(
    app: App,
    component: C,
    options: OffscreenOptions,
) -> Result<Vec<u8>, DesktopError>
where
    C: Component + 'static,
    C::Properties: Default + 'static,
{
    render_offscreen_with_props(app, component, C::Properties::default(), options)
}

/// Renders the initial frame of a `tui-lipan` component with explicit properties offscreen to PNG
/// bytes.
pub fn render_offscreen_with_props<C>(
    app: App,
    component: C,
    props: C::Properties,
    options: OffscreenOptions,
) -> Result<Vec<u8>, DesktopError>
where
    C: Component + 'static,
    C::Properties: 'static,
{
    let fonts = build_fonts(&options.font, options.scale, options.strict_fonts)?;
    let cell = fonts.metrics().cell;
    let columns = options.columns.max(1);
    let rows = options.rows.max(1);
    let mut profile = HostProfile::new(
        columns,
        rows,
        HostPixelSize {
            width: cell.width,
            height: cell.height,
        },
    );
    profile.color_scheme = options.color_scheme.map(to_host_color_scheme);
    profile.palette = Some(options.palette.to_host_colors());

    let mut hosted = HostedApp::new(app, component, props, profile, ())?;
    let size = PixelSize {
        width: u32::from(columns).saturating_mul(cell.width),
        height: u32::from(rows).saturating_mul(cell.height),
    };
    let mut frame_scene = FrameScene::new(fonts, options.palette);

    for _ in 0..8 {
        match hosted.advance()? {
            Wait::Now => {
                if let Some(frame) = hosted.frame()? {
                    let generation = frame.generation;
                    frame_scene.update(&frame, size);
                    drop(frame);
                    hosted.presented(generation, PresentOutcome::Presented);
                    break;
                }
            }
            Wait::Exit | Wait::Until(_) | Wait::Idle => break,
        }
    }

    let (scene, fonts) = frame_scene.rendering().ok_or(RenderError::NothingDrawn)?;
    let mut renderer = Renderer::offscreen(AdapterChoice::System)?;
    renderer.render(scene, fonts, || {})?;
    let pixels = renderer.pixels()?;
    pixels
        .to_png()
        .map_err(|err| DesktopError::Capture(io::Error::other(err)))
}

fn build_fonts(
    config: &FontConfig,
    scale: ScaleFactor,
    strict: bool,
) -> Result<Fonts, DesktopError> {
    let fonts = Fonts::new(config.clone(), scale)?;
    if strict && let Some(family) = fonts.missing_families().first() {
        return Err(DesktopError::MissingFontFamily(family.clone()));
    }
    Ok(fonts)
}

struct PendingInit<C: Component> {
    app: App,
    component: C,
    props: C::Properties,
}

enum SurfaceState {
    Suspended,
    Unconfigured(SurfaceTarget),
    Configured {
        target: SurfaceTarget,
        renderer: Box<Renderer>,
    },
}

impl SurfaceState {
    fn renderer(&mut self) -> Result<&mut Renderer, DesktopError> {
        if let Self::Unconfigured(target) = self {
            let renderer = Box::new(Renderer::for_window(target.clone(), AdapterChoice::System)?);
            *self = Self::Configured {
                target: target.clone(),
                renderer,
            };
        }
        match self {
            Self::Configured { renderer, .. } => Ok(renderer),
            Self::Suspended | Self::Unconfigured(_) => Err(DesktopError::Render(
                RenderError::Surface(String::from("window surface is unavailable")),
            )),
        }
    }

    fn reset_to_unconfigured(&mut self) {
        if let Self::Configured { target, .. } = self {
            let target = target.clone();
            *self = Self::Unconfigured(target);
        }
    }
}

struct DesktopApp<C: Component> {
    pending_init: Option<PendingInit<C>>,
    hosted: Option<HostedApp<C>>,
    bridge: Option<ServiceBridge>,
    scene: FrameScene,
    scale: ScaleFactor,
    grid: [u16; 2],
    cell_pixels: [u32; 2],
    surface: SurfaceState,
    input: InputAdapter,
    options: DesktopOptions,
    system_color_scheme: Option<ColorScheme>,
    frame_ready: bool,
    last_presented_gen: Option<u64>,
    loss_recoveries: u8,
    capture_done: bool,
    capture_deadline: Option<Instant>,
    capture_exit_pending: bool,
    metrics: MetricsLog,
    pending_key_at: Option<Instant>,
}

impl<C: Component + 'static> DesktopApp<C> {
    fn effective_color_scheme(&self) -> Option<ColorScheme> {
        self.options.theme.or(self.system_color_scheme)
    }

    fn sync_viewport(&mut self, viewport: Viewport) -> Result<(), DesktopError> {
        let scale = ScaleFactor(viewport.scale);
        if self.scale != scale {
            self.scene.set_scale(scale)?;
            self.scale = scale;
            self.input.reset_scroll();
        }
        let cell = self.scene.metrics().cell;
        let cell_pixels = [cell.width, cell.height];
        let grid = grid_for_pixels(viewport.physical_size, cell_pixels);
        if grid != self.grid || cell_pixels != self.cell_pixels {
            self.grid = grid;
            self.cell_pixels = cell_pixels;
            if let Some(capture) = &self.options.capture
                && !self.capture_done
                && !capture.delay.is_zero()
                && self.capture_deadline.is_some()
            {
                self.capture_deadline = Some(Instant::now() + capture.delay);
            }
            if let Some(hosted) = &mut self.hosted {
                hosted.dispatch(HostEvent::Resize(host_resize(grid, cell_pixels)));
            }
        }
        Ok(())
    }

    fn handle_color_scheme_change(&mut self, system_scheme: Option<ColorScheme>) {
        self.system_color_scheme = system_scheme;
        let effective = self.effective_color_scheme();
        if let Some(bridge) = &self.bridge {
            bridge.set_color_scheme(effective);
        }
        if let (Some(hosted), Some(scheme)) = (&mut self.hosted, effective) {
            hosted.dispatch(HostEvent::ColorScheme(to_host_color_scheme(scheme)));
        }
        let next_palette = self.options.palette.resolve(effective);
        if self.scene.set_palette(next_palette) {
            if let Some(bridge) = &self.bridge {
                bridge.set_palette(self.scene.palette());
            }
            if let Some(hosted) = &mut self.hosted {
                hosted.dispatch(HostEvent::Palette(self.scene.palette().to_host_colors()));
            }
        }
    }

    fn handle_loss(
        &mut self,
        generation: Option<u64>,
        err: RenderError,
    ) -> Result<DrawStatus, DesktopError> {
        self.scene.invalidate();
        self.surface.reset_to_unconfigured();
        self.frame_ready = true;
        if let (Some(hosted), Some(gen_id)) = (&mut self.hosted, generation) {
            hosted.presented(gen_id, PresentOutcome::Lost);
        }
        self.loss_recoveries = self.loss_recoveries.saturating_add(1);
        if self.loss_recoveries > MAX_LOSS_RECOVERIES {
            return Err(DesktopError::Render(err));
        }
        Ok(DrawStatus::RetryAt(Instant::now() + LOSS_RECOVERY_DELAY))
    }

    fn capture_if_armed(&mut self) -> Result<(), DesktopError> {
        if self.capture_done {
            return Ok(());
        }
        let Some(capture) = &self.options.capture else {
            return Ok(());
        };
        if !capture.delay.is_zero() {
            let now = Instant::now();
            match self.capture_deadline {
                None => {
                    self.capture_deadline = Some(now + capture.delay);
                    return Ok(());
                }
                Some(deadline) if now < deadline => return Ok(()),
                Some(_) => {}
            }
        }
        self.write_capture_now()
    }

    fn write_capture_now(&mut self) -> Result<(), DesktopError> {
        if self.capture_done {
            return Ok(());
        }
        let Some(capture) = &self.options.capture else {
            return Ok(());
        };
        let SurfaceState::Configured { renderer, .. } = &self.surface else {
            return Ok(());
        };
        let png = renderer
            .pixels()?
            .to_png()
            .map_err(|err| DesktopError::Capture(io::Error::other(err)))?;
        if let Some(parent) = capture.path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        fs::write(&capture.path, png)?;
        self.capture_done = true;
        self.capture_deadline = None;
        if capture.exit_after_capture {
            self.capture_exit_pending = true;
        }
        Ok(())
    }

    fn draw_fresh_frame(
        &mut self,
        viewport: Viewport,
        window: &mut WindowServices<'_>,
        before_present: impl FnOnce(),
    ) -> Result<DrawStatus, DesktopError> {
        let size = PixelSize {
            width: viewport.physical_size[0],
            height: viewport.physical_size[1],
        };
        let Some(hosted) = &mut self.hosted else {
            return Ok(DrawStatus::Complete);
        };
        let frame_opt = hosted.frame()?;
        let generation = if let Some(frame) = frame_opt {
            let gen_id = frame.generation;
            self.scene.update(&frame, size);
            Some(gen_id)
        } else {
            None
        };
        if let Some(bridge) = &self.bridge {
            bridge.flush(window, self.cell_pixels);
        }

        let Some(gen_id) = generation else {
            // `Wait::Now` had non-frame work or nothing changed; repaint retained scene on expose
            // and advance again immediately.
            if let Some((scene, fonts)) = self.scene.rendering() {
                let renderer = self.surface.renderer()?;
                renderer.expose();
                let _ = renderer.render(scene, fonts, before_present)?;
            }
            return Ok(DrawStatus::Continue);
        };

        let render_result = {
            let renderer = self.surface.renderer()?;
            let (scene, fonts) = self.scene.rendering().ok_or(RenderError::NothingDrawn)?;
            renderer.render(scene, fonts, before_present)
        };

        match render_result {
            Ok(Outcome::Presented) => {
                self.scene.submitted();
                self.loss_recoveries = 0;
                self.last_presented_gen = Some(gen_id);
                if let Some(hosted) = &mut self.hosted {
                    hosted.presented(gen_id, PresentOutcome::Presented);
                }
                self.metrics
                    .record_present(viewport, self.pending_key_at.take());
                self.capture_if_armed()?;
                Ok(DrawStatus::Continue)
            }
            Ok(Outcome::Unchanged) => {
                self.scene.submitted();
                self.loss_recoveries = 0;
                self.last_presented_gen = Some(gen_id);
                if let Some(hosted) = &mut self.hosted {
                    hosted.presented(gen_id, PresentOutcome::Presented);
                }
                self.pending_key_at = None;
                Ok(DrawStatus::Continue)
            }
            Ok(Outcome::Skipped(Skip::Busy)) => {
                self.frame_ready = true;
                if let Some(hosted) = &mut self.hosted {
                    hosted.presented(gen_id, PresentOutcome::NotPresented);
                }
                Ok(DrawStatus::RetryAt(Instant::now() + BUSY_RETRY_DELAY))
            }
            Ok(Outcome::Skipped(Skip::ZeroSize | Skip::Occluded)) => {
                if let Some(hosted) = &mut self.hosted {
                    hosted.presented(gen_id, PresentOutcome::NotPresented);
                }
                Ok(DrawStatus::Complete)
            }
            Err(err @ (RenderError::DeviceLost(_) | RenderError::Surface(_))) => {
                self.handle_loss(Some(gen_id), err)
            }
            Err(err) => {
                if let Some(hosted) = &mut self.hosted {
                    hosted.presented(gen_id, PresentOutcome::Lost);
                }
                Err(DesktopError::Render(err))
            }
        }
    }

    fn redraw_retained(
        &mut self,
        before_present: impl FnOnce(),
    ) -> Result<DrawStatus, DesktopError> {
        if self.scene.scene().is_none() {
            return Ok(DrawStatus::Complete);
        }
        let render_result = {
            let renderer = self.surface.renderer()?;
            renderer.expose();
            let (scene, fonts) = self.scene.rendering().ok_or(RenderError::NothingDrawn)?;
            renderer.render(scene, fonts, before_present)
        };
        match render_result {
            Ok(Outcome::Presented) => {
                self.loss_recoveries = 0;
                self.capture_if_armed()?;
                Ok(if self.capture_exit_pending {
                    DrawStatus::Continue
                } else {
                    DrawStatus::Complete
                })
            }
            Ok(Outcome::Unchanged | Outcome::Skipped(Skip::ZeroSize | Skip::Occluded)) => {
                Ok(DrawStatus::Complete)
            }
            Ok(Outcome::Skipped(Skip::Busy)) => {
                Ok(DrawStatus::RetryAt(Instant::now() + BUSY_RETRY_DELAY))
            }
            Err(err @ (RenderError::DeviceLost(_) | RenderError::Surface(_))) => {
                self.handle_loss(self.last_presented_gen, err)
            }
            Err(err) => Err(DesktopError::Render(err)),
        }
    }
}

impl<C: Component + 'static> WindowApp for DesktopApp<C> {
    type Error = DesktopError;

    fn resume(
        &mut self,
        target: SurfaceTarget,
        window: &mut WindowServices<'_>,
        waker: Waker,
    ) -> Result<(), DesktopError> {
        let viewport = window.viewport();
        self.surface = SurfaceState::Unconfigured(target);
        self.system_color_scheme = window.color_scheme();

        let scale = ScaleFactor(viewport.scale);
        if self.scale != scale {
            self.scene.set_scale(scale)?;
            self.scale = scale;
        }
        let effective_scheme = self.effective_color_scheme();
        let palette = self.options.palette.resolve(effective_scheme);
        self.scene.set_palette(palette);

        let cell = self.scene.metrics().cell;
        self.cell_pixels = [cell.width, cell.height];
        self.grid = grid_for_pixels(viewport.physical_size, self.cell_pixels);

        if let Some(init) = self.pending_init.take() {
            let bridge = ServiceBridge::new(
                Some(window.clipboard_handle()),
                effective_scheme,
                self.scene.palette(),
                window.drag_drop_support(),
            );
            let mut profile = HostProfile::new(
                self.grid[0],
                self.grid[1],
                HostPixelSize {
                    width: cell.width,
                    height: cell.height,
                },
            );
            profile.color_scheme = effective_scheme.map(to_host_color_scheme);
            profile.palette = Some(self.scene.palette().to_host_colors());

            let mut hosted = HostedApp::new(
                init.app,
                init.component,
                init.props,
                profile,
                bridge.host_services(),
            )?;
            let wake_handle = waker;
            hosted.set_waker(Arc::new(move || {
                let _ = wake_handle.wake();
            }));
            bridge.flush(window, self.cell_pixels);
            self.hosted = Some(hosted);
            self.bridge = Some(bridge);
        } else {
            self.scene.invalidate();
            if let Some(hosted) = &mut self.hosted {
                let wake_handle = waker;
                hosted.set_waker(Arc::new(move || {
                    let _ = wake_handle.wake();
                }));
                hosted.dispatch(HostEvent::Resize(host_resize(self.grid, self.cell_pixels)));
            }
        }
        Ok(())
    }

    fn suspend(&mut self) {
        self.surface = SurfaceState::Suspended;
        self.scene.invalidate();
        self.frame_ready = false;
        if let (Some(hosted), Some(gen_id)) = (&mut self.hosted, self.last_presented_gen.take()) {
            hosted.presented(gen_id, PresentOutcome::Lost);
        }
    }

    fn update(&mut self, mut update: Update<'_>) -> Result<Schedule, DesktopError> {
        if self.capture_exit_pending {
            return Ok(Schedule::Exit);
        }
        self.sync_viewport(update.viewport)?;

        if let Some(key_at) = update.first_key_at
            && self.pending_key_at.is_none()
        {
            self.pending_key_at = Some(key_at);
        }

        let mut host_events = Vec::with_capacity(update.input.len());
        let mut dropped_files = None;
        let mut color_scheme_update = None;
        for event in update.input {
            match event {
                Input::ColorSchemeChanged(scheme) => {
                    color_scheme_update = Some(*scheme);
                }
                Input::Focused(focused) => {
                    self.scene.set_focused(*focused);
                }
                _ => {}
            }
            if let Some(files) =
                self.input
                    .translate(event, self.cell_pixels, self.grid, &mut host_events)
            {
                dropped_files = Some(files);
            }
        }

        if let Some(scheme) = color_scheme_update {
            self.handle_color_scheme_change(scheme);
        }
        if let (Some(bridge), Some(files)) = (&self.bridge, dropped_files) {
            bridge.set_dropped_files(files);
        }

        let Some(hosted) = &mut self.hosted else {
            return Ok(Schedule::Wait);
        };
        for event in host_events {
            hosted.dispatch(event);
        }

        let wait = loop {
            let wait = hosted.advance()?;
            if let Some(bridge) = &self.bridge {
                bridge.flush(&mut update.window, self.cell_pixels);
                let synthetic = bridge.take_synthetic_events();
                if synthetic.is_empty() || matches!(wait, Wait::Exit) {
                    break wait;
                }
                for event in synthetic {
                    hosted.dispatch(event);
                }
            } else {
                break wait;
            }
        };

        if let Some(deadline) = self.capture_deadline
            && !self.capture_done
            && update.now >= deadline
        {
            self.write_capture_now()?;
            if self.capture_exit_pending {
                return Ok(Schedule::Exit);
            }
        }

        let capture_deadline = (!self.capture_done)
            .then_some(self.capture_deadline)
            .flatten();

        Ok(match wait {
            Wait::Exit => {
                self.frame_ready = false;
                Schedule::Exit
            }
            Wait::Now => {
                self.frame_ready = true;
                Schedule::Redraw {
                    deadline: capture_deadline,
                }
            }
            Wait::Until(deadline) => {
                self.frame_ready = false;
                let next = capture_deadline.map_or(deadline, |cap| cap.min(deadline));
                Schedule::UpdateAt(next)
            }
            Wait::Idle => {
                self.frame_ready = false;
                self.pending_key_at = None;
                capture_deadline.map_or(Schedule::Wait, Schedule::UpdateAt)
            }
        })
    }

    fn draw(
        &mut self,
        viewport: Viewport,
        window: &mut WindowServices<'_>,
        before_present: impl FnOnce(),
    ) -> Result<DrawStatus, DesktopError> {
        if self.frame_ready {
            self.frame_ready = false;
            self.draw_fresh_frame(viewport, window, before_present)
        } else {
            self.redraw_retained(before_present)
        }
    }
}

struct MetricsLog {
    path: Option<PathBuf>,
    started_at: Instant,
    first_frame_logged: bool,
}

impl MetricsLog {
    fn from_env(started_at: Instant) -> Self {
        let path = env::var_os(METRICS_ENV)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        Self {
            path,
            started_at,
            first_frame_logged: false,
        }
    }

    fn record_present(&mut self, viewport: Viewport, key_at: Option<Instant>) {
        let Some(path) = &self.path else {
            return;
        };
        let now = Instant::now();
        let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) else {
            return;
        };
        if self.first_frame_logged {
            let _ = writeln!(
                file,
                "frame scale={} width={} height={}",
                viewport.scale, viewport.physical_size[0], viewport.physical_size[1]
            );
        } else {
            self.first_frame_logged = true;
            let cold_us = now.saturating_duration_since(self.started_at).as_micros();
            let _ = writeln!(
                file,
                "first_frame cold_start_us={cold_us} scale={} width={} height={}",
                viewport.scale, viewport.physical_size[0], viewport.physical_size[1]
            );
        }
        if let Some(key_at) = key_at {
            let latency_us = now.saturating_duration_since(key_at).as_micros();
            let _ = writeln!(file, "key_to_present_us={latency_us}");
        }
    }
}

#[cfg(test)]
mod tests {
    use tui_lipan::prelude::*;

    use super::*;

    struct HelloApp;

    impl Component for HelloApp {
        type Message = ();
        type Properties = ();
        type State = ();

        fn create_state(&self, (): &()) {}

        fn update(&mut self, (): (), _ctx: &mut Context<Self>) -> tui_lipan::Update {
            tui_lipan::Update::none()
        }

        fn view(&self, _ctx: &Context<Self>) -> Element {
            Text::new("Hello desktop").into()
        }
    }

    #[test]
    fn theme_palette_resolves_adaptive_and_fixed() {
        let adaptive = ThemePalette::default();
        assert_eq!(adaptive.resolve(Some(ColorScheme::Light)), Palette::light());
        assert_eq!(adaptive.resolve(Some(ColorScheme::Dark)), Palette::dark());
        assert_eq!(adaptive.resolve(None), Palette::dark());

        let custom = Palette {
            background: [1, 2, 3],
            ..Palette::dark()
        };
        let fixed = ThemePalette::Fixed(custom.clone());
        assert_eq!(fixed.resolve(Some(ColorScheme::Light)), custom);
    }

    #[test]
    fn offscreen_render_produces_valid_png() {
        let png = render_offscreen(
            App::new(),
            HelloApp,
            OffscreenOptions {
                columns: 24,
                rows: 4,
                ..OffscreenOptions::default()
            },
        )
        .expect("offscreen render");
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    }
}
