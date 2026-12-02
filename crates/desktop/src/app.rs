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
use tui_lipan_desktop_render::{
    AdapterChoice, Outcome, RenderError, Renderer, Scene, Skip, Warmup, WarmupStatus,
};
use tui_lipan_desktop_text::{FontConfig, FontError, Fonts, PixelSize, ScaleFactor};
use tui_lipan_desktop_window::{
    self as window, ColorScheme, DrawStatus, Input, Schedule, SurfaceTarget, Update, Viewport,
    Waker, WindowApp, WindowError, WindowOptions, WindowServices,
};

use crate::input::{InputAdapter, grid_for_pixels, host_resize};
use crate::palette::Palette;
use crate::scene::FrameScene;
use crate::services::{ServiceBridge, to_host_color_scheme};

/// Environment variable read by [`CaptureOptions::from_env`] for the output PNG path.
pub const CAPTURE_ENV: &str = "TUI_LIPAN_DESKTOP_CAPTURE";

/// Environment variable read by [`CaptureOptions::from_env`] to exit after writing the PNG.
pub const CAPTURE_EXIT_ENV: &str = "TUI_LIPAN_DESKTOP_CAPTURE_EXIT";

/// Environment variable read by [`CaptureOptions::from_env`] for the settle delay in milliseconds.
pub const CAPTURE_DELAY_ENV: &str = "TUI_LIPAN_DESKTOP_CAPTURE_DELAY_MS";

const BUSY_RETRY_DELAY: Duration = Duration::from_millis(16);
const LOSS_RECOVERY_DELAY: Duration = Duration::from_millis(50);
const MAX_LOSS_RECOVERIES: u8 = 5;
const DEFAULT_MAX_SURFACES: usize = 16;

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
    /// Explicit initial size in logical pixels.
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
    /// Reads opt-in capture settings from `TUI_LIPAN_DESKTOP_CAPTURE`,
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

/// Read the launch token issued by a Wayland compositor or X11 window manager.
pub fn launch_activation_token() -> Option<tui_lipan::host::ActivationToken> {
    std::env::var("XDG_ACTIVATION_TOKEN")
        .ok()
        .filter(|token| !token.is_empty())
        .or_else(|| {
            std::env::var("DESKTOP_STARTUP_ID")
                .ok()
                .filter(|token| !token.is_empty())
        })
        .map(tui_lipan::host::ActivationToken::new)
}

/// Configuration for running a `tui-lipan` application in a native window.
///
/// [`DesktopOptions::default`] reads no environment variables and writes no files. Opt in to
/// live-window captures with [`DesktopOptions::with_capture`] (or [`CaptureOptions::from_env`])
/// and frame-timing logs with [`DesktopOptions::with_metrics`].
#[derive(Clone, Debug)]
pub struct DesktopOptions {
    /// Token issued by a desktop launcher when this process was started.
    pub activation_token: Option<tui_lipan::host::ActivationToken>,
    /// Application ID used by Wayland and as the X11 window class.
    pub app_id: Option<String>,
    pub title: String,
    pub size: WindowSize,
    pub font: FontConfig,
    pub palette: ThemePalette,
    /// Optional window-chrome and color-scheme override (`None` follows the system).
    pub theme: Option<ColorScheme>,
    /// Optional live-window PNG capture (`None` by default).
    pub capture: Option<CaptureOptions>,
    /// Optional file path for appending frame and key-to-present timing metrics (`None` by default).
    pub metrics: Option<PathBuf>,
    /// Reject missing explicitly-configured font families instead of falling back.
    pub strict_fonts: bool,
    /// Opacity (`0.0..=1.0`) of the default window background (`1.0` = opaque).
    pub background_opacity: f32,
}

impl Default for DesktopOptions {
    fn default() -> Self {
        Self {
            title: String::from("tui-lipan"),
            activation_token: None,
            app_id: None,
            size: WindowSize::default(),
            font: FontConfig::default(),
            palette: ThemePalette::default(),
            theme: None,
            capture: None,
            metrics: None,
            strict_fonts: false,
            background_opacity: 1.0,
        }
    }
}

impl DesktopOptions {
    #[must_use]
    pub fn with_activation_token(
        mut self,
        token: Option<tui_lipan::host::ActivationToken>,
    ) -> Self {
        self.activation_token = token;
        self
    }

    #[must_use]
    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    /// Use the same ID as the installed desktop file, without the `.desktop` suffix.
    #[must_use]
    pub fn with_app_id(mut self, id: impl Into<String>) -> Self {
        self.app_id = Some(id.into());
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

    #[must_use]
    pub fn with_metrics(mut self, path: impl Into<PathBuf>) -> Self {
        self.metrics = Some(path.into());
        self
    }

    #[must_use]
    pub fn with_background_opacity(mut self, opacity: f32) -> Self {
        self.background_opacity = if opacity.is_finite() {
            opacity.clamp(0.0, 1.0)
        } else {
            1.0
        };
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
    /// Opacity (`0.0..=1.0`) of the default window background (`1.0` = opaque).
    pub background_opacity: f32,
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
            background_opacity: 1.0,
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
    // Start primary GPU instance creation off-thread immediately so driver/ICD probing overlaps
    // with font loading and window setup and never stalls the native event loop.
    let gpu_warmup = Warmup::start();
    let initial_scale = ScaleFactor(1.0);
    let fonts = build_fonts(&options.font, initial_scale, options.strict_fonts)?;
    let (logical_size, cell_size_target) = match options.size {
        WindowSize::Logical { width, height } => ([width.max(1.0), height.max(1.0)], None),
        WindowSize::Cells { columns, rows } => {
            let cols = columns.max(1);
            let rows = rows.max(1);
            let cell = fonts.metrics().cell;
            (
                [
                    f64::from(u32::from(cols).saturating_mul(cell.width)),
                    f64::from(u32::from(rows).saturating_mul(cell.height)),
                ],
                Some([cols, rows]),
            )
        }
    };

    let initial_palette = options.palette.resolve(options.theme);
    let metrics = MetricsLog::new(options.metrics.clone(), started_at);
    let background_opacity = if options.background_opacity.is_finite() {
        options.background_opacity.clamp(0.0, 1.0)
    } else {
        1.0
    };
    let window_options = WindowOptions {
        activation_token: options.activation_token.clone(),
        app_id: options.app_id.clone(),
        title: options.title.clone(),
        logical_size,
        theme: options.theme,
        transparent: background_opacity < 1.0,
    };
    let mut scene = FrameScene::new(fonts, initial_palette);
    scene.set_background_opacity(background_opacity);
    let desktop_app = DesktopApp {
        pending_init: Some(PendingInit {
            app,
            component,
            props,
        }),
        hosted: None,
        bridge: None,
        scene,
        scale: initial_scale,
        grid: [0, 0],
        cell_pixels: [0, 0],
        initial_logical_size: logical_size,
        cell_size_target,
        last_requested_size: None,
        surface: SurfaceState::Suspended,
        gpu_warmup,
        presentation: PresentationDriver::default(),
        input: InputAdapter::default(),
        options,
        system_color_scheme: None,
        capture_done: false,
        capture_deadline: None,
        capture_exit_pending: false,
        metrics,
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
    let _gpu_warmup = Warmup::start();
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
    profile.max_surfaces = DEFAULT_MAX_SURFACES;

    let mut hosted = HostedApp::new(app, component, props, profile, ())?;
    let size = PixelSize {
        width: u32::from(columns).saturating_mul(cell.width),
        height: u32::from(rows).saturating_mul(cell.height),
    };
    let mut frame_scene = FrameScene::new(fonts, options.palette);
    frame_scene.set_background_opacity(options.background_opacity);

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

/// Abstract GPU presentation target so the presentation state machine can be unit-tested without
/// a native window.
trait RenderTarget {
    fn expose(&mut self) -> Result<(), DesktopError>;
    fn render(
        &mut self,
        scene: &Scene,
        fonts: &mut Fonts,
        before_present: impl FnOnce(),
    ) -> Result<Outcome, RenderError>;
    fn reset_after_loss(&mut self);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PresentationStep {
    /// A new or retained frame was presented to the display.
    Presented { continue_update: bool },
    /// Nothing was drawn or the frame was unchanged/deferred.
    NoPresent(DrawStatus),
}

/// Manages frame pulling, truthful `PresentOutcome` reporting, occlusion recovery, and GPU loss
/// recovery between [`HostedApp`], [`FrameScene`], and a [`RenderTarget`].
#[derive(Debug, Default)]
struct PresentationDriver {
    /// `HostedApp::advance` returned `Wait::Now`.
    frame_ready: bool,
    /// A frame handed out by `HostedApp::frame` has not been presented yet (`Busy`, `Occluded`,
    /// `ZeroSize`, or `Lost`) and must be pulled and reported when the window can draw again.
    unpresented: bool,
    /// A GPU/surface loss occurred while redrawing a retained scene; the next draw must repaint
    /// even if `HostedApp::frame` returns `None`.
    lost_repaint_pending: bool,
    /// Most recent generation returned by `HostedApp::frame`, whether presented yet or not.
    last_handed_gen: Option<u64>,
    /// Consecutive transient loss recovery attempts.
    loss_recoveries: u8,
}

impl PresentationDriver {
    fn set_frame_ready(&mut self, ready: bool) {
        self.frame_ready = ready;
    }

    fn on_suspend<C: Component>(
        &mut self,
        hosted: Option<&mut HostedApp<C>>,
        scene: &mut FrameScene,
    ) {
        scene.mark_full_damage();
        self.frame_ready = false;
        self.lost_repaint_pending = true;
        if let (Some(hosted), Some(gen_id)) = (hosted, self.last_handed_gen) {
            hosted.presented(gen_id, PresentOutcome::Lost);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw<C: Component, T: RenderTarget>(
        &mut self,
        hosted: &mut HostedApp<C>,
        scene: &mut FrameScene,
        target: &mut T,
        size: PixelSize,
        exposed: bool,
        before_present: impl FnOnce(),
        mut on_frame_pulled: impl FnMut(),
    ) -> Result<PresentationStep, DesktopError> {
        let should_pull = self.frame_ready || self.unpresented;
        let force_repaint = exposed || self.lost_repaint_pending;
        self.frame_ready = false;

        if should_pull {
            let frame_opt = hosted.frame()?;
            let generation = if let Some(frame) = frame_opt {
                let gen_id = frame.generation;
                self.last_handed_gen = Some(gen_id);
                scene.update(&frame, size);
                Some(gen_id)
            } else {
                None
            };
            on_frame_pulled();

            if let Some(gen_id) = generation {
                return self.present_fresh(
                    hosted,
                    scene,
                    target,
                    gen_id,
                    force_repaint,
                    before_present,
                );
            }

            // `frame()` returned `None`: only repaint if the window surface itself was exposed or
            // recovering from GPU loss. Never paint a frame without damage.
            self.unpresented = false;
            if !force_repaint {
                return Ok(PresentationStep::NoPresent(DrawStatus::Continue));
            }
            return self.present_retained(hosted, scene, target, true, before_present);
        }

        if !force_repaint {
            return Ok(PresentationStep::NoPresent(DrawStatus::Complete));
        }
        self.present_retained(hosted, scene, target, false, before_present)
    }

    fn present_fresh<C: Component, T: RenderTarget>(
        &mut self,
        hosted: &mut HostedApp<C>,
        scene: &mut FrameScene,
        target: &mut T,
        gen_id: u64,
        force_repaint: bool,
        before_present: impl FnOnce(),
    ) -> Result<PresentationStep, DesktopError> {
        if force_repaint {
            target.expose()?;
        }
        let render_result = {
            let (rendered_scene, fonts) = scene.rendering().ok_or(RenderError::NothingDrawn)?;
            target.render(rendered_scene, fonts, before_present)
        };
        match render_result {
            Ok(Outcome::Presented) => {
                scene.submitted();
                self.unpresented = false;
                self.lost_repaint_pending = false;
                self.loss_recoveries = 0;
                hosted.presented(gen_id, PresentOutcome::Presented);
                Ok(PresentationStep::Presented {
                    continue_update: true,
                })
            }
            Ok(Outcome::Unchanged) => {
                scene.submitted();
                self.unpresented = false;
                self.lost_repaint_pending = false;
                self.loss_recoveries = 0;
                hosted.presented(gen_id, PresentOutcome::Presented);
                Ok(PresentationStep::NoPresent(DrawStatus::Continue))
            }
            Ok(Outcome::Skipped(Skip::Busy)) => {
                self.unpresented = true;
                hosted.presented(gen_id, PresentOutcome::NotPresented);
                Ok(PresentationStep::NoPresent(DrawStatus::RetryAt(
                    Instant::now() + BUSY_RETRY_DELAY,
                )))
            }
            Ok(Outcome::Skipped(Skip::ZeroSize | Skip::Occluded)) => {
                self.unpresented = true;
                hosted.presented(gen_id, PresentOutcome::NotPresented);
                Ok(PresentationStep::NoPresent(DrawStatus::Complete))
            }
            Err(err @ (RenderError::DeviceLost(_) | RenderError::Surface(_))) => {
                self.unpresented = true;
                self.handle_loss(hosted, scene, target, err)
            }
            Err(err) => {
                self.unpresented = true;
                hosted.presented(gen_id, PresentOutcome::Lost);
                Err(DesktopError::Render(err))
            }
        }
    }

    fn present_retained<C: Component, T: RenderTarget>(
        &mut self,
        hosted: &mut HostedApp<C>,
        scene: &mut FrameScene,
        target: &mut T,
        continue_after: bool,
        before_present: impl FnOnce(),
    ) -> Result<PresentationStep, DesktopError> {
        if scene.scene().is_none() {
            self.lost_repaint_pending = false;
            return Ok(PresentationStep::NoPresent(if continue_after {
                DrawStatus::Continue
            } else {
                DrawStatus::Complete
            }));
        }
        if let Err(err) = target.expose() {
            return match err {
                DesktopError::Render(
                    render_err @ (RenderError::DeviceLost(_) | RenderError::Surface(_)),
                ) => self.handle_loss(hosted, scene, target, render_err),
                other => Err(other),
            };
        }
        let render_result = {
            let (rendered_scene, fonts) = scene.rendering().ok_or(RenderError::NothingDrawn)?;
            target.render(rendered_scene, fonts, before_present)
        };
        match render_result {
            Ok(Outcome::Presented) => {
                scene.submitted();
                self.lost_repaint_pending = false;
                self.loss_recoveries = 0;
                Ok(PresentationStep::Presented {
                    continue_update: continue_after,
                })
            }
            Ok(Outcome::Unchanged | Outcome::Skipped(Skip::ZeroSize | Skip::Occluded)) => {
                if !matches!(render_result, Ok(Outcome::Skipped(_))) {
                    self.lost_repaint_pending = false;
                }
                Ok(PresentationStep::NoPresent(if continue_after {
                    DrawStatus::Continue
                } else {
                    DrawStatus::Complete
                }))
            }
            Ok(Outcome::Skipped(Skip::Busy)) => Ok(PresentationStep::NoPresent(
                DrawStatus::RetryAt(Instant::now() + BUSY_RETRY_DELAY),
            )),
            Err(err @ (RenderError::DeviceLost(_) | RenderError::Surface(_))) => {
                self.handle_loss(hosted, scene, target, err)
            }
            Err(err) => Err(DesktopError::Render(err)),
        }
    }

    fn handle_loss<C: Component, T: RenderTarget>(
        &mut self,
        hosted: &mut HostedApp<C>,
        scene: &mut FrameScene,
        target: &mut T,
        err: RenderError,
    ) -> Result<PresentationStep, DesktopError> {
        scene.mark_full_damage();
        target.reset_after_loss();
        self.lost_repaint_pending = true;
        if let Some(gen_id) = self.last_handed_gen {
            hosted.presented(gen_id, PresentOutcome::Lost);
        }
        self.loss_recoveries = self.loss_recoveries.saturating_add(1);
        if self.loss_recoveries > MAX_LOSS_RECOVERIES {
            return Err(DesktopError::Render(err));
        }
        Ok(PresentationStep::NoPresent(DrawStatus::RetryAt(
            Instant::now() + LOSS_RECOVERY_DELAY,
        )))
    }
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
            if let Some(adapter) = renderer.adapter() {
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "tui-lipan-desktop: {} adapter {:?} (driver {:?}, software {})",
                    adapter.backend,
                    adapter.name,
                    adapter.driver,
                    adapter.software
                );
            }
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
}

impl RenderTarget for SurfaceState {
    fn expose(&mut self) -> Result<(), DesktopError> {
        self.renderer()?.expose();
        Ok(())
    }

    fn render(
        &mut self,
        scene: &Scene,
        fonts: &mut Fonts,
        before_present: impl FnOnce(),
    ) -> Result<Outcome, RenderError> {
        let renderer = match self.renderer() {
            Ok(renderer) => renderer,
            Err(DesktopError::Render(err)) => return Err(err),
            Err(err) => return Err(RenderError::Surface(err.to_string())),
        };
        renderer.render(scene, fonts, before_present)
    }

    fn reset_after_loss(&mut self) {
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
    initial_logical_size: [f64; 2],
    /// Requested cell grid still honored on initial real-scale negotiation until the user/WM
    /// resizes the window.
    cell_size_target: Option<[u16; 2]>,
    last_requested_size: Option<[u32; 2]>,
    surface: SurfaceState,
    gpu_warmup: Warmup,
    presentation: PresentationDriver,
    input: InputAdapter,
    options: DesktopOptions,
    system_color_scheme: Option<ColorScheme>,
    capture_done: bool,
    capture_deadline: Option<Instant>,
    capture_exit_pending: bool,
    metrics: MetricsLog,
    pending_key_at: Option<Instant>,
}

impl<C: Component + 'static> DesktopApp<C> {
    fn sync_accessibility(
        hosted: &HostedApp<C>,
        window: &mut WindowServices<'_>,
        cell_pixels: [u32; 2],
        frame_pulled: bool,
    ) {
        if window.accessibility_active()
            && (frame_pulled || window.accessibility_needs_initial_tree())
        {
            window.update_accessibility(&hosted.semantics(), cell_pixels);
        }
    }

    fn effective_color_scheme(&self) -> Option<ColorScheme> {
        self.options.theme.or(self.system_color_scheme)
    }

    fn maybe_request_initial_cell_size(
        &mut self,
        viewport: Viewport,
        scale_changed: bool,
        window: &mut WindowServices<'_>,
    ) {
        let Some([cols, rows]) = self.cell_size_target else {
            return;
        };
        let cell = self.scene.metrics().cell;
        let desired = [
            u32::from(cols).saturating_mul(cell.width),
            u32::from(rows).saturating_mul(cell.height),
        ];

        if !scale_changed {
            let matches_requested = self
                .last_requested_size
                .is_some_and(|req| within_rounding(viewport.physical_size, req));
            let expected_initial = [
                round_positive(self.initial_logical_size[0] * viewport.scale),
                round_positive(self.initial_logical_size[1] * viewport.scale),
            ];
            let matches_initial = within_rounding(viewport.physical_size, expected_initial);
            if !matches_requested && !matches_initial {
                // The user or a tiling WM chose a different size: stop auto-sizing.
                self.cell_size_target = None;
                return;
            }
        }

        if viewport.physical_size != desired && self.last_requested_size != Some(desired) {
            self.last_requested_size = Some(desired);
            window.request_physical_size(desired);
        }
    }

    fn sync_viewport(
        &mut self,
        viewport: Viewport,
        window: &mut WindowServices<'_>,
    ) -> Result<(), DesktopError> {
        let scale = ScaleFactor(viewport.scale);
        let scale_changed = self.scale != scale;
        if scale_changed {
            self.scene.set_scale(scale)?;
            self.scale = scale;
        }
        self.maybe_request_initial_cell_size(viewport, scale_changed, window);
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
        let scale_changed = self.scale != scale;
        if scale_changed {
            self.scene.set_scale(scale)?;
            self.scale = scale;
        }
        self.maybe_request_initial_cell_size(viewport, scale_changed, window);

        let effective_scheme = self.effective_color_scheme();
        let palette = self.options.palette.resolve(effective_scheme);
        self.scene.set_palette(palette);

        let cell = self.scene.metrics().cell;
        self.cell_pixels = [cell.width, cell.height];
        self.grid = grid_for_pixels(viewport.physical_size, self.cell_pixels);

        let wake_gpu = waker.clone();
        self.gpu_warmup.on_ready(move || {
            let _ = wake_gpu.wake();
        });

        if let Some(init) = self.pending_init.take() {
            let bridge = ServiceBridge::new(
                Some(window.clipboard_handle()),
                effective_scheme,
                self.scene.palette(),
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
            profile.max_surfaces = DEFAULT_MAX_SURFACES;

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
            self.scene.mark_full_damage();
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
        self.presentation
            .on_suspend(self.hosted.as_mut(), &mut self.scene);
    }

    fn update(&mut self, mut update: Update<'_>) -> Result<Schedule, DesktopError> {
        if self.capture_exit_pending {
            return Ok(Schedule::Exit);
        }
        self.sync_viewport(update.viewport, &mut update.window)?;

        if let Some(key_at) = update.first_key_at
            && self.pending_key_at.is_none()
        {
            self.pending_key_at = Some(key_at);
        }

        let mut host_events = Vec::with_capacity(update.input.len());
        let mut color_scheme_update = None;
        for event in update.input {
            match event {
                Input::ColorSchemeChanged(scheme) => {
                    color_scheme_update = Some(*scheme);
                }
                Input::Focused(focused) => {
                    self.scene.set_focused(*focused);
                }
                Input::Clipboard(clip_event) => {
                    if let Some(bridge) = &self.bridge {
                        bridge.handle_clipboard_event(clip_event);
                    }
                }
                Input::UrlOpened(url_event) => {
                    if let Some(bridge) = &self.bridge {
                        bridge.handle_url_event(url_event);
                    }
                }
                Input::Notification(notif_event) => {
                    if let Some(bridge) = &self.bridge {
                        bridge.handle_notification_event(notif_event);
                    }
                }
                _ => {}
            }
            self.input
                .translate(event, self.cell_pixels, self.grid, &mut host_events);
        }

        if let Some(scheme) = color_scheme_update {
            self.handle_color_scheme_change(scheme);
        }

        let Some(hosted) = &mut self.hosted else {
            return Ok(Schedule::Wait);
        };
        for event in host_events {
            hosted.dispatch(event);
        }

        let wait = hosted.advance()?;
        if let Some(bridge) = &self.bridge {
            bridge.flush(&mut update.window, self.cell_pixels);
        }
        Self::sync_accessibility(hosted, &mut update.window, self.cell_pixels, false);

        if let Some(deadline) = self.capture_deadline
            && !self.capture_done
            && update.now >= deadline
        {
            self.write_capture_now()?;
            if self.capture_exit_pending {
                return Ok(Schedule::Exit);
            }
        }

        if let WarmupStatus::Failed(detail) = self.gpu_warmup.status() {
            return Err(DesktopError::Render(RenderError::Internal(detail)));
        }

        let capture_deadline = (!self.capture_done)
            .then_some(self.capture_deadline)
            .flatten();

        Ok(match wait {
            Wait::Exit => {
                self.presentation.set_frame_ready(false);
                Schedule::Exit
            }
            Wait::Now => {
                self.presentation.set_frame_ready(true);
                match self.gpu_warmup.status() {
                    WarmupStatus::Ready => Schedule::Redraw {
                        deadline: capture_deadline,
                    },
                    WarmupStatus::Pending => {
                        capture_deadline.map_or(Schedule::Wait, Schedule::UpdateAt)
                    }
                    WarmupStatus::Failed(detail) => {
                        return Err(DesktopError::Render(RenderError::Internal(detail)));
                    }
                }
            }
            Wait::Until(deadline) => {
                self.presentation.set_frame_ready(false);
                let next = capture_deadline.map_or(deadline, |cap| cap.min(deadline));
                Schedule::UpdateAt(next)
            }
            Wait::Idle => {
                self.presentation.set_frame_ready(false);
                self.pending_key_at = None;
                capture_deadline.map_or(Schedule::Wait, Schedule::UpdateAt)
            }
        })
    }

    fn draw(
        &mut self,
        viewport: Viewport,
        exposed: bool,
        window: &mut WindowServices<'_>,
        before_present: impl FnOnce(),
    ) -> Result<DrawStatus, DesktopError> {
        match self.gpu_warmup.status() {
            WarmupStatus::Ready => {}
            WarmupStatus::Pending => return Ok(DrawStatus::Complete),
            WarmupStatus::Failed(detail) => {
                return Err(DesktopError::Render(RenderError::Internal(detail)));
            }
        }
        let Some(hosted) = &mut self.hosted else {
            return Ok(DrawStatus::Complete);
        };
        let size = PixelSize {
            width: viewport.physical_size[0],
            height: viewport.physical_size[1],
        };
        let bridge = self.bridge.as_ref();
        let cell_pixels = self.cell_pixels;
        let mut pulled_frame = false;
        let step = self.presentation.draw(
            hosted,
            &mut self.scene,
            &mut self.surface,
            size,
            exposed,
            before_present,
            || {
                pulled_frame = true;
                if let Some(bridge) = bridge {
                    bridge.flush(window, cell_pixels);
                }
            },
        )?;
        Self::sync_accessibility(hosted, window, cell_pixels, pulled_frame);

        match step {
            PresentationStep::Presented { continue_update } => {
                self.metrics
                    .record_present(viewport, self.grid, self.pending_key_at.take());
                self.capture_if_armed()?;
                Ok(if continue_update || self.capture_exit_pending {
                    DrawStatus::Continue
                } else {
                    DrawStatus::Complete
                })
            }
            PresentationStep::NoPresent(status) => {
                if matches!(status, DrawStatus::Continue) {
                    self.pending_key_at = None;
                }
                Ok(status)
            }
        }
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn round_positive(value: f64) -> u32 {
    if !value.is_finite() || value <= 1.0 {
        1
    } else {
        value.round().min(f64::from(u32::MAX)) as u32
    }
}

fn within_rounding(actual: [u32; 2], expected: [u32; 2]) -> bool {
    actual[0].abs_diff(expected[0]) <= 2 && actual[1].abs_diff(expected[1]) <= 2
}

struct MetricsLog {
    path: Option<PathBuf>,
    started_at: Instant,
    first_frame_logged: bool,
}

impl MetricsLog {
    fn new(path: Option<PathBuf>, started_at: Instant) -> Self {
        Self {
            path,
            started_at,
            first_frame_logged: false,
        }
    }

    fn record_present(&mut self, viewport: Viewport, grid: [u16; 2], key_at: Option<Instant>) {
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
                "frame scale={} width={} height={} cols={} rows={}",
                viewport.scale,
                viewport.physical_size[0],
                viewport.physical_size[1],
                grid[0],
                grid[1]
            );
        } else {
            self.first_frame_logged = true;
            let cold_us = now.saturating_duration_since(self.started_at).as_micros();
            let _ = writeln!(
                file,
                "first_frame cold_start_us={cold_us} scale={} width={} height={} cols={} rows={}",
                viewport.scale,
                viewport.physical_size[0],
                viewport.physical_size[1],
                grid[0],
                grid[1]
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
    use std::collections::VecDeque;

    use tui_lipan::automation::ClockMode;
    use tui_lipan::prelude::*;
    use tui_lipan_desktop_render::Damage as RenderDamage;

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

    struct CounterApp;

    impl Component for CounterApp {
        type Message = ();
        type Properties = ();
        type State = u32;

        fn create_state(&self, (): &()) -> u32 {
            0
        }

        fn update(&mut self, (): (), _ctx: &mut Context<Self>) -> tui_lipan::Update {
            tui_lipan::Update::none()
        }

        fn on_key(&mut self, key: KeyEvent, ctx: &mut Context<Self>) -> KeyUpdate {
            if key.code == KeyCode::Char('+') {
                ctx.state += 1;
                return KeyUpdate::handled(tui_lipan::Update::render());
            }
            KeyUpdate::unhandled(tui_lipan::Update::none())
        }

        fn view(&self, ctx: &Context<Self>) -> Element {
            Text::new(format!("Count: {}", ctx.state)).into()
        }
    }

    struct FakeTarget {
        outcomes: VecDeque<std::result::Result<Outcome, RenderError>>,
        render_calls: usize,
        expose_calls: usize,
        reset_calls: usize,
        seen_damage: Vec<RenderDamage>,
    }

    impl FakeTarget {
        fn new(
            outcomes: impl IntoIterator<Item = std::result::Result<Outcome, RenderError>>,
        ) -> Self {
            Self {
                outcomes: outcomes.into_iter().collect(),
                render_calls: 0,
                expose_calls: 0,
                reset_calls: 0,
                seen_damage: Vec::new(),
            }
        }
    }

    impl RenderTarget for FakeTarget {
        fn expose(&mut self) -> std::result::Result<(), DesktopError> {
            self.expose_calls += 1;
            Ok(())
        }

        fn render(
            &mut self,
            scene: &Scene,
            _fonts: &mut Fonts,
            before_present: impl FnOnce(),
        ) -> std::result::Result<Outcome, RenderError> {
            self.render_calls += 1;
            if let Some(surface) = scene.surfaces.first() {
                self.seen_damage.push(surface.damage.clone());
            }
            let outcome = self
                .outcomes
                .pop_front()
                .expect("fake target outcome sequence exhausted");
            if matches!(outcome, Ok(Outcome::Presented)) {
                before_present();
            }
            outcome
        }

        fn reset_after_loss(&mut self) {
            self.reset_calls += 1;
        }
    }

    fn test_fonts() -> Fonts {
        Fonts::with_font_data(
            FontConfig::default(),
            ScaleFactor(1.0),
            [include_bytes!("../../text/tests/fonts/JetBrainsMono-Regular.ttf").to_vec()],
        )
        .expect("embedded font")
    }

    fn make_hosted() -> (HostedApp<CounterApp>, FrameScene, PixelSize) {
        let fonts = test_fonts();
        let cell = fonts.metrics().cell;
        let mut profile = HostProfile::new(
            20,
            4,
            HostPixelSize {
                width: cell.width,
                height: cell.height,
            },
        );
        profile.clock = ClockMode::Controlled;
        let hosted = HostedApp::new(App::new(), CounterApp, (), profile, ()).expect("hosted");
        let size = PixelSize {
            width: 20 * cell.width,
            height: 4 * cell.height,
        };
        (hosted, FrameScene::new(fonts, Palette::default()), size)
    }

    fn send_plus(hosted: &mut HostedApp<CounterApp>) {
        hosted.advance_clock(Duration::from_millis(50));
        hosted.dispatch(HostEvent::Key(KeyEvent::new(
            KeyCode::Char('+'),
            KeyMods::NONE,
        )));
    }

    #[test]
    fn default_options_read_no_env_and_have_no_capture_or_metrics() {
        let opts = DesktopOptions::default();
        assert!(opts.capture.is_none());
        assert!(opts.metrics.is_none());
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

    struct TestHarness {
        hosted: HostedApp<CounterApp>,
        scene: FrameScene,
        driver: PresentationDriver,
        target: FakeTarget,
        size: PixelSize,
    }

    impl TestHarness {
        fn new(
            outcomes: impl IntoIterator<Item = std::result::Result<Outcome, RenderError>>,
        ) -> Self {
            let (hosted, scene, size) = make_hosted();
            Self {
                hosted,
                scene,
                driver: PresentationDriver::default(),
                target: FakeTarget::new(outcomes),
                size,
            }
        }

        fn draw(&mut self, exposed: bool) -> PresentationStep {
            self.driver
                .draw(
                    &mut self.hosted,
                    &mut self.scene,
                    &mut self.target,
                    self.size,
                    exposed,
                    || {},
                    || {},
                )
                .expect("draw")
        }

        fn trigger_key(&mut self) {
            send_plus(&mut self.hosted);
            assert_eq!(self.hosted.advance().expect("advance"), Wait::Now);
            self.driver.set_frame_ready(true);
        }
    }

    #[test]
    fn presentation_driver_handles_presented_busy_occluded_and_unchanged() {
        let mut h = TestHarness::new([
            Ok(Outcome::Presented),
            Ok(Outcome::Skipped(Skip::Busy)),
            Ok(Outcome::Presented),
            Ok(Outcome::Skipped(Skip::Occluded)),
            Ok(Outcome::Presented),
            Ok(Outcome::Unchanged),
        ]);

        // 1. Initial frame -> Presented.
        assert_eq!(h.hosted.advance().expect("advance"), Wait::Now);
        h.driver.set_frame_ready(true);
        assert_eq!(
            h.draw(false),
            PresentationStep::Presented {
                continue_update: true
            }
        );
        assert_eq!(h.hosted.advance().expect("advance"), Wait::Idle);

        // 2. Busy -> NotPresented + RetryAt -> retry presents and settles to Idle.
        h.trigger_key();
        assert!(matches!(
            h.draw(false),
            PresentationStep::NoPresent(DrawStatus::RetryAt(_))
        ));
        assert!(h.driver.unpresented);
        assert_eq!(
            h.draw(false),
            PresentationStep::Presented {
                continue_update: true
            }
        );
        assert!(!h.driver.unpresented);
        assert_eq!(h.hosted.advance().expect("advance"), Wait::Idle);

        // 3. Occluded -> NotPresented + Complete; coming back (exposed=true) pulls & reports Presented.
        h.trigger_key();
        assert_eq!(
            h.draw(false),
            PresentationStep::NoPresent(DrawStatus::Complete)
        );
        assert!(h.driver.unpresented);
        assert_eq!(
            h.draw(true),
            PresentationStep::Presented {
                continue_update: true
            }
        );
        assert!(!h.driver.unpresented);
        assert!(h.hosted.frame().expect("frame").is_none());
        assert_eq!(h.hosted.advance().expect("advance"), Wait::Idle);

        // 4. Unchanged -> still reported Presented so HostedApp releases pending damage.
        h.trigger_key();
        assert_eq!(
            h.draw(false),
            PresentationStep::NoPresent(DrawStatus::Continue)
        );
        assert!(!h.driver.unpresented);
        assert!(h.hosted.frame().expect("frame").is_none());
        assert_eq!(h.hosted.advance().expect("advance"), Wait::Idle);
        assert!(h.target.outcomes.is_empty());
    }

    #[test]
    fn presentation_driver_skips_no_damage_draws_and_recovers_from_loss() {
        let mut h = TestHarness::new([
            Ok(Outcome::Presented),
            Ok(Outcome::Skipped(Skip::Busy)),
            Err(RenderError::DeviceLost(String::from("simulated loss"))),
            Ok(Outcome::Presented),
            Err(RenderError::DeviceLost(String::from("expose loss"))),
            Ok(Outcome::Presented),
        ]);

        assert_eq!(h.hosted.advance().expect("advance"), Wait::Now);
        h.driver.set_frame_ready(true);
        let _ = h.draw(false);
        assert_eq!(h.hosted.advance().expect("advance"), Wait::Idle);
        assert_eq!(h.target.render_calls, 1);

        // frame() is None and exposed=false -> zero renders (no frame without damage).
        h.driver.set_frame_ready(true);
        assert_eq!(
            h.draw(false),
            PresentationStep::NoPresent(DrawStatus::Continue)
        );
        assert_eq!(h.target.render_calls, 1);

        // Busy (NotPresented) then DeviceLost on retry -> Lost reported with latest handed gen,
        // forcing a full-damage frame on recovery.
        h.trigger_key();
        let _ = h.draw(false);
        assert!(matches!(
            h.draw(false),
            PresentationStep::NoPresent(DrawStatus::RetryAt(_))
        ));
        assert_eq!(h.target.reset_calls, 1);
        assert_eq!(h.hosted.advance().expect("advance after loss"), Wait::Now);
        h.driver.set_frame_ready(true);
        assert_eq!(
            h.draw(false),
            PresentationStep::Presented {
                continue_update: true
            }
        );
        assert_eq!(h.target.seen_damage.last(), Some(&RenderDamage::Full));
        assert_eq!(h.hosted.advance().expect("advance"), Wait::Idle);

        // Exposed when frame() is None + DeviceLost -> goes through handle_loss (not Err) and
        // repaints the full retained scene on recovery.
        h.driver.set_frame_ready(true);
        assert!(matches!(
            h.draw(true),
            PresentationStep::NoPresent(DrawStatus::RetryAt(_))
        ));
        assert_eq!(h.target.reset_calls, 2);
        assert_eq!(
            h.draw(false),
            PresentationStep::Presented {
                continue_update: false
            }
        );
        assert_eq!(h.target.seen_damage.last(), Some(&RenderDamage::Full));
        assert!(h.target.outcomes.is_empty());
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
