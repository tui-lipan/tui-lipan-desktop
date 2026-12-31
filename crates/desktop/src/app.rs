use std::cell::{RefCell, RefMut};
use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use thiserror::Error;
use tui_lipan::App;
use tui_lipan::core::component::Component;
use tui_lipan::host::{
    BoxedHostedApp, HostEvent, HostProfile, HostServices, HostWindowId, HostedApp,
    PixelSize as HostPixelSize, PresentOutcome, Reply, ServiceError as HostServiceError, Wait,
    WindowFont, WindowRequest, WindowSizeHint,
};
use tui_lipan_desktop_render::{
    AdapterChoice, GpuContext, Outcome, RenderError, Renderer, Scene, Skip, Warmup, WarmupStatus,
    WindowTarget,
};
use tui_lipan_desktop_text::{
    FontConfig, FontError, Fonts, PixelSize, ScaleFactor, SystemFontSnapshot, SystemFonts,
};
use tui_lipan_desktop_window::{
    self as window, ColorScheme, DrawStatus, Input, Schedule, SurfaceTarget, Update, Viewport,
    Waker, WindowApp, WindowError, WindowOptions, WindowServices,
};
use tui_lipan_desktop_window::{MacosOptionAsAlt, MacosTitlebar, WindowIcon};

use crate::font::{WindowFonts, font_config};
use crate::input::{InputAdapter, grid_for_pixels, host_resize};
use crate::metrics::{DisplayTrace, FrameSteps, MetricsLog, Painted, PendingKey};
use crate::palette::Palette;
use crate::scene::FrameScene;
use crate::services::{
    AppearanceRequest, FontRequest, ServiceBridge, WindowOp, to_host_color_scheme,
};
use crate::translucency::TranslucentCells;

/// Environment variable read by [`CaptureOptions::from_env`] for the output PNG path.
pub const CAPTURE_ENV: &str = "TUI_LIPAN_DESKTOP_CAPTURE";

/// Environment variable read by [`CaptureOptions::from_env`] to exit after writing the PNG.
pub const CAPTURE_EXIT_ENV: &str = "TUI_LIPAN_DESKTOP_CAPTURE_EXIT";

/// Environment variable read by [`CaptureOptions::from_env`] for the settle delay in milliseconds.
pub const CAPTURE_DELAY_ENV: &str = "TUI_LIPAN_DESKTOP_CAPTURE_DELAY_MS";

const BUSY_RETRY_DELAY: Duration = Duration::from_millis(16);
const LOSS_RECOVERY_DELAY: Duration = Duration::from_millis(50);
const MAX_LOSS_RECOVERIES: u8 = 5;
/// Room for every pane of a busy workspace to keep a surface of its own, twice over while a
/// workspace switch shows two, plus the overlays above them.
const DEFAULT_MAX_SURFACES: usize = 32;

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

/// Receives local files and folders opened through the desktop shell.
#[derive(Clone)]
pub struct OpenDocumentsHandler(Arc<dyn Fn(Vec<PathBuf>) + Send + Sync>);

impl std::fmt::Debug for OpenDocumentsHandler {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OpenDocumentsHandler")
            .finish_non_exhaustive()
    }
}

/// Configuration for running a `tui-lipan` application in a native window.
///
/// [`DesktopOptions::default`] reads no environment variables and writes no files. Opt in to
/// live-window captures with [`DesktopOptions::with_capture`] (or [`CaptureOptions::from_env`])
/// and frame-timing logs with [`DesktopOptions::with_metrics`].
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct DesktopOptions {
    /// Token issued by a desktop launcher when this process was started.
    pub activation_token: Option<tui_lipan::host::ActivationToken>,
    /// Application ID used by Wayland, as the X11 window class, and as the AUMID of Windows
    /// notifications.
    pub app_id: Option<String>,
    pub title: String,
    pub size: WindowSize,
    /// File for remembering the initial window's size and position between launches.
    pub window_geometry_file: Option<PathBuf>,
    /// Inner padding `[horizontal, vertical]` around the terminal grid in logical pixels.
    pub window_padding: [u16; 2],
    /// Use native drawing for eligible widgets. Enabled by default with `native-render`.
    #[cfg(feature = "native-render")]
    pub native_rendering: bool,
    /// Opt in to proportional labels and individually shaped lines with native drawing.
    #[cfg(feature = "native-render")]
    pub native_text: bool,
    /// Opt in to proportional `DocumentView` prose and reflow independently of native text.
    #[cfg(feature = "native-render")]
    pub native_paragraphs: bool,
    pub font: FontConfig,
    /// A font catalog also available to the application, if it lists installed fonts.
    pub system_fonts: Option<SystemFonts>,
    pub palette: ThemePalette,
    /// Optional window-chrome and color-scheme override (`None` follows the system).
    pub theme: Option<ColorScheme>,
    /// Optional live-window PNG capture (`None` by default).
    pub capture: Option<CaptureOptions>,
    /// Optional file path for appending frame timings and a trace of each key press from its event
    /// to the display (`None` by default).
    pub metrics: Option<PathBuf>,
    /// Reject missing explicitly-configured font families instead of falling back.
    pub strict_fonts: bool,
    /// Opacity (`0.0..=1.0`) of the default window background (`1.0` = opaque).
    pub background_opacity: f32,
    /// Which cell backgrounds [`Self::background_opacity`] reaches (only the window background's
    /// color by default).
    pub translucent_cells: TranslucentCells,
    /// Which macOS Option keys act as Alt shortcuts.
    pub macos_option_as_alt: MacosOptionAsAlt,
    /// Style of the native macOS title bar.
    pub macos_titlebar: MacosTitlebar,
    /// The app icon for the Dock or windows where supported.
    pub icon: Option<WindowIcon>,
    /// Callback for OS requests to open local documents. Set with [`Self::with_open_documents`].
    pub open_documents: Option<OpenDocumentsHandler>,
}

impl Default for DesktopOptions {
    fn default() -> Self {
        Self {
            title: String::from("tui-lipan"),
            activation_token: None,
            app_id: None,
            size: WindowSize::default(),
            window_geometry_file: None,
            window_padding: [0, 0],
            #[cfg(feature = "native-render")]
            native_rendering: true,
            #[cfg(feature = "native-render")]
            native_text: false,
            #[cfg(feature = "native-render")]
            native_paragraphs: false,
            font: FontConfig::default(),
            system_fonts: None,
            palette: ThemePalette::default(),
            theme: None,
            capture: None,
            metrics: None,
            strict_fonts: false,
            background_opacity: 1.0,
            translucent_cells: TranslucentCells::WindowBackground,
            macos_option_as_alt: MacosOptionAsAlt::default(),
            macos_titlebar: MacosTitlebar::default(),
            icon: None,
            open_documents: None,
        }
    }
}

impl DesktopOptions {
    /// Enable native drawing for eligible widgets in this app and its child windows.
    /// Disabling it keeps the app on the cell grid. Embedded panes can still supply
    /// their own drawing commands.
    #[cfg(feature = "native-render")]
    #[must_use]
    pub fn with_native_rendering(mut self, enabled: bool) -> Self {
        self.native_rendering = enabled;
        self
    }

    /// Shape eligible labels and individual lines proportionally in this app and its child
    /// windows. Off by default. Requires native drawing.
    #[cfg(feature = "native-render")]
    #[must_use]
    pub fn with_native_text(mut self, enabled: bool) -> Self {
        self.native_text = enabled;
        self
    }

    /// Shape and reflow eligible `DocumentView` prose while leaving other text as configured
    /// by [`Self::with_native_text`]. Off by default. Requires native drawing.
    #[cfg(feature = "native-render")]
    #[must_use]
    pub fn with_native_paragraphs(mut self, enabled: bool) -> Self {
        self.native_paragraphs = enabled;
        self
    }

    /// Handle files and folders opened by Finder, the Dock, or `open -a` on macOS.
    ///
    /// Declare the supported document types in the app bundle's `Info.plist`.
    /// The callback runs on the event-loop thread once the first window has mounted.
    /// Other platforms deliver document paths as command-line arguments.
    #[must_use]
    pub fn with_open_documents(
        mut self,
        handler: impl Fn(Vec<PathBuf>) + Send + Sync + 'static,
    ) -> Self {
        self.open_documents = Some(OpenDocumentsHandler(Arc::new(handler)));
        self
    }

    /// Choose which Option keys act as Alt shortcuts on macOS.
    #[must_use]
    pub fn with_macos_option_as_alt(mut self, option_as_alt: MacosOptionAsAlt) -> Self {
        self.macos_option_as_alt = option_as_alt;
        self
    }

    /// Choose the native macOS title bar style.
    #[must_use]
    pub fn with_macos_titlebar(mut self, titlebar: MacosTitlebar) -> Self {
        self.macos_titlebar = titlebar;
        self
    }

    /// Set the process icon and apply it to new windows on platforms with window icons.
    #[must_use]
    pub fn with_icon(mut self, icon: WindowIcon) -> Self {
        self.icon = Some(icon);
        self
    }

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

    /// Use the same ID as the installed desktop file, without the `.desktop` suffix. Windows shows
    /// the app's notifications under it.
    #[must_use]
    pub fn with_app_id(mut self, id: impl Into<String>) -> Self {
        self.app_id = Some(id.into());
        self
    }

    /// Restore the first window's normal bounds, falling back to the configured size.
    /// The parent directory must exist. Persistence is best effort.
    #[must_use]
    pub fn with_window_geometry_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.window_geometry_file = Some(path.into());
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

    /// Add inner padding `[horizontal, vertical]` around the terminal grid in logical pixels.
    #[must_use]
    pub fn with_window_padding(mut self, horizontal: u16, vertical: u16) -> Self {
        self.window_padding = [horizontal, vertical];
        self
    }

    #[must_use]
    pub fn with_font(mut self, font: FontConfig) -> Self {
        self.font = font;
        self
    }

    /// Share a system font catalog with the application.
    #[must_use]
    pub fn with_system_fonts(mut self, fonts: SystemFonts) -> Self {
        self.system_fonts = Some(fonts);
        self
    }

    /// Use the same point-based base font settings accepted by the window host service.
    #[must_use]
    pub fn with_window_font(self, font: WindowFont) -> Self {
        self.with_font(font_config(font))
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

    /// Sets which cell backgrounds [`Self::background_opacity`] reaches.
    #[must_use]
    pub fn with_translucent_cells(mut self, cells: TranslucentCells) -> Self {
        self.translucent_cells = cells;
        self
    }
}

fn desktop_profile(
    [columns, rows]: [u16; 2],
    cell: PixelSize,
    scheme: Option<ColorScheme>,
    palette: &Palette,
    #[cfg(feature = "native-render")] native_rendering: bool,
    #[cfg(feature = "native-render")] native_text: bool,
    #[cfg(feature = "native-render")] native_paragraphs: bool,
) -> HostProfile {
    let mut profile = HostProfile::new(
        columns,
        rows,
        HostPixelSize {
            width: cell.width,
            height: cell.height,
        },
    );
    profile.color_scheme = scheme.map(to_host_color_scheme);
    profile.palette = Some(palette.to_host_colors());
    profile.max_surfaces = DEFAULT_MAX_SURFACES;
    #[cfg(feature = "native-render")]
    {
        profile.native_rendering = native_rendering;
        profile.native_text = native_rendering && native_text;
        profile.native_paragraphs = native_rendering && native_paragraphs;
    }
    profile
}

/// Configuration for headless offscreen rendering without opening a window.
#[derive(Clone, Debug)]
pub struct OffscreenOptions {
    pub columns: u16,
    pub rows: u16,
    pub scale: ScaleFactor,
    /// Use native drawing for eligible widgets. Enabled by default with `native-render`.
    #[cfg(feature = "native-render")]
    pub native_rendering: bool,
    /// Opt in to proportional labels and individually shaped lines with native drawing.
    #[cfg(feature = "native-render")]
    pub native_text: bool,
    /// Opt in to proportional `DocumentView` prose and reflow independently of native text.
    #[cfg(feature = "native-render")]
    pub native_paragraphs: bool,
    pub font: FontConfig,
    pub palette: Palette,
    pub color_scheme: Option<ColorScheme>,
    pub strict_fonts: bool,
    /// Opacity (`0.0..=1.0`) of the default window background (`1.0` = opaque).
    pub background_opacity: f32,
    /// Which cell backgrounds [`Self::background_opacity`] reaches.
    pub translucent_cells: TranslucentCells,
}

impl Default for OffscreenOptions {
    fn default() -> Self {
        Self {
            columns: 100,
            rows: 32,
            scale: ScaleFactor(1.0),
            #[cfg(feature = "native-render")]
            native_rendering: true,
            #[cfg(feature = "native-render")]
            native_text: false,
            #[cfg(feature = "native-render")]
            native_paragraphs: false,
            font: FontConfig::default(),
            palette: Palette::default(),
            color_scheme: Some(ColorScheme::Dark),
            strict_fonts: false,
            background_opacity: 1.0,
            translucent_cells: TranslucentCells::WindowBackground,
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
    let mut fonts = FontPool::new(&options);
    let initial_fonts = fonts.latest();
    let initial_cell = initial_fonts.at_scale(initial_scale)?.metrics().cell;
    let (logical_size, cell_size_target) =
        resolve_window_size(options.size, initial_cell, options.window_padding);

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
        window_padding: options.window_padding,
        theme: options.theme,
        transparent: background_opacity < 1.0,
        macos_option_as_alt: options.macos_option_as_alt,
        macos_titlebar: options.macos_titlebar,
        icon: options.icon.clone(),
        at_pointer: false,
    };

    let geometry = options
        .window_geometry_file
        .clone()
        .map(window::GeometryFile::load);
    let initial_mount = InitialMount {
        shared_fonts: initial_fonts,
        build: Box::new(move |profile, services| {
            HostedApp::new(app, component, props, profile, services).map(BoxedHostedApp::from)
        }),
        initial_logical_size: logical_size,
        cell_size_target: if geometry
            .as_ref()
            .is_some_and(window::GeometryFile::restoring)
        {
            None
        } else {
            cell_size_target
        },
    };

    let desktop_app = DesktopApp {
        initial_mount: Some(initial_mount),
        pending_mounts: HashMap::new(),
        windows: HashMap::new(),
        live_windows: Rc::new(RefCell::new(HashSet::new())),
        fonts,
        shared_gpu: SharedGpuState::default(),
        gpu_warmup,
        options,
        background_opacity,
        system_color_scheme: None,
        text_scale: 1.0,
        capture_done: false,
        capture_deadline: None,
        capture_exit_pending: false,
        metrics,
    };

    window::run_with_geometry(window_options, desktop_app, geometry).map_err(|err| match err {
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
    let mut fonts = validate_fonts(
        Fonts::new(options.font.clone(), options.scale)?,
        options.strict_fonts,
    )?;
    let cell = fonts.metrics().cell;
    let columns = options.columns.max(1);
    let rows = options.rows.max(1);
    let profile = desktop_profile(
        [columns, rows],
        cell,
        options.color_scheme,
        &options.palette,
        #[cfg(feature = "native-render")]
        options.native_rendering,
        #[cfg(feature = "native-render")]
        options.native_text,
        #[cfg(feature = "native-render")]
        options.native_paragraphs,
    );

    let mut hosted = HostedApp::new(app, component, props, profile, ())?;
    let size = PixelSize {
        width: u32::from(columns).saturating_mul(cell.width),
        height: u32::from(rows).saturating_mul(cell.height),
    };
    let mut frame_scene = FrameScene::new(options.palette);
    frame_scene.set_background_opacity(options.background_opacity);
    frame_scene.set_translucent_cells(options.translucent_cells);

    for _ in 0..8 {
        match hosted.advance()? {
            Wait::Now => {
                if let Some(frame) = hosted.frame()? {
                    let generation = frame.generation;
                    frame_scene.update(&mut fonts, &frame, size);
                    drop(frame);
                    hosted.presented(generation, PresentOutcome::Presented);
                    break;
                }
            }
            Wait::Exit | Wait::Until(_) | Wait::Idle => break,
        }
    }

    let scene = frame_scene.scene().ok_or(RenderError::NothingDrawn)?;
    let mut renderer = Renderer::offscreen(AdapterChoice::System)?;
    renderer.render(scene, &mut fonts, || {})?;
    let pixels = renderer.pixels()?;
    pixels
        .to_png()
        .map_err(|err| DesktopError::Capture(io::Error::other(err)))
}

fn validate_fonts(fonts: Fonts, strict: bool) -> Result<Fonts, DesktopError> {
    if strict && let Some(family) = fonts.missing_families().first() {
        return Err(DesktopError::MissingFontFamily(family.clone()));
    }
    Ok(fonts)
}

fn resolve_window_size(
    size: WindowSize,
    cell: PixelSize,
    padding: [u16; 2],
) -> ([f64; 2], Option<[u16; 2]>) {
    match size {
        WindowSize::Logical { width, height } => ([width.max(1.0), height.max(1.0)], None),
        WindowSize::Cells { columns, rows } => {
            let cols = columns.max(1);
            let rows = rows.max(1);
            let pad_x = u32::from(padding[0]).saturating_mul(2);
            let pad_y = u32::from(padding[1]).saturating_mul(2);
            (
                [
                    f64::from(
                        u32::from(cols)
                            .saturating_mul(cell.width)
                            .saturating_add(pad_x),
                    ),
                    f64::from(
                        u32::from(rows)
                            .saturating_mul(cell.height)
                            .saturating_add(pad_y),
                    ),
                ],
                Some([cols, rows]),
            )
        }
    }
}

/// Shares one glyph cache per catalog snapshot and display scale. Windows keep their generation
/// alive as long as their retained scenes can refer to it.
struct PooledFonts {
    snapshot: SystemFontSnapshot,
    config: FontConfig,
    strict: bool,
    by_scale: RefCell<Vec<(u64, Fonts)>>,
}

impl PooledFonts {
    fn at_scale(&self, scale: ScaleFactor) -> Result<RefMut<'_, Fonts>, DesktopError> {
        let key = scale.0.to_bits();
        let mut scales = self.by_scale.borrow_mut();
        let index = if let Some(index) = scales.iter().position(|(bits, _)| *bits == key) {
            index
        } else {
            let fonts =
                Fonts::with_system_font_snapshot(self.config.clone(), scale, &self.snapshot)?;
            let index = scales.len();
            scales.push((key, validate_fonts(fonts, self.strict)?));
            index
        };
        Ok(RefMut::map(scales, |scales| &mut scales[index].1))
    }
}

struct FontPool {
    system_fonts: SystemFonts,
    latest: Rc<PooledFonts>,
}

impl FontPool {
    fn new(options: &DesktopOptions) -> Self {
        let system_fonts = options
            .system_fonts
            .clone()
            .unwrap_or_else(SystemFonts::discover);
        Self {
            latest: Rc::new(PooledFonts {
                snapshot: system_fonts.snapshot(),
                config: options.font.clone(),
                strict: options.strict_fonts,
                by_scale: RefCell::default(),
            }),
            system_fonts,
        }
    }

    fn latest(&mut self) -> Rc<PooledFonts> {
        let snapshot = self.system_fonts.snapshot();
        if self.latest.snapshot != snapshot {
            self.latest = Rc::new(PooledFonts {
                snapshot,
                config: self.latest.config.clone(),
                strict: self.latest.strict,
                by_scale: RefCell::default(),
            });
        }
        Rc::clone(&self.latest)
    }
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
/// recovery between [`BoxedHostedApp`], [`FrameScene`], and a [`RenderTarget`].
#[derive(Debug, Default)]
struct PresentationDriver {
    /// `HostedApp::advance` returned `Wait::Now`.
    frame_ready: bool,
    /// A frame handed out by `HostedApp::frame` has not been presented yet (`Busy`, `Occluded`,
    /// `ZeroSize`, or `Lost`) and must be pulled and reported when the window can draw again.
    unpresented: bool,
    /// A retained-scene repaint has not completed yet (after GPU/surface loss, or after an
    /// expose/resize redraw was skipped); the next draw must repaint even if `HostedApp::frame`
    /// returns `None` and `exposed` is `false`.
    retained_repaint_pending: bool,
    /// Most recent generation returned by `HostedApp::frame`, whether presented yet or not.
    last_handed_gen: Option<u64>,
    /// Consecutive transient loss recovery attempts.
    loss_recoveries: u8,
    /// When the last `draw` got new cells. `None` if it repainted the retained scene or drew nothing.
    painted: Option<Painted>,
}

impl PresentationDriver {
    fn set_frame_ready(&mut self, ready: bool) {
        self.frame_ready = ready;
    }

    fn on_suspend(&mut self, hosted: &mut BoxedHostedApp, scene: &mut FrameScene) {
        scene.mark_full_damage();
        self.frame_ready = false;
        self.retained_repaint_pending = true;
        if let Some(gen_id) = self.last_handed_gen {
            hosted.presented(gen_id, PresentOutcome::Lost);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw<T: RenderTarget>(
        &mut self,
        hosted: &mut BoxedHostedApp,
        scene: &mut FrameScene,
        fonts: &mut Fonts,
        target: &mut T,
        size: PixelSize,
        exposed: bool,
        before_present: impl FnOnce(),
        mut on_frame_pulled: impl FnMut(),
    ) -> Result<PresentationStep, DesktopError> {
        let should_pull = self.frame_ready || self.unpresented;
        let force_repaint = exposed || self.retained_repaint_pending;
        self.frame_ready = false;
        self.painted = None;

        if should_pull {
            let frame_opt = hosted.frame()?;
            let generation = if let Some(frame) = frame_opt {
                let cells_at = Instant::now();
                let gen_id = frame.generation;
                self.last_handed_gen = Some(gen_id);
                scene.update(fonts, &frame, size);
                self.painted = Some(Painted {
                    cells_at,
                    scene_at: Instant::now(),
                });
                Some(gen_id)
            } else {
                None
            };
            on_frame_pulled();

            if let Some(gen_id) = generation {
                return self.present_fresh(
                    hosted,
                    scene,
                    fonts,
                    target,
                    gen_id,
                    force_repaint,
                    before_present,
                );
            }

            // `frame()` returned `None`: only repaint if the window surface itself was exposed,
            // resized, or recovering from a skipped/lost repaint. Never paint without damage.
            self.unpresented = false;
            let resized = scene.set_size(size);
            if !force_repaint && !resized {
                return Ok(PresentationStep::NoPresent(DrawStatus::Continue));
            }
            return self.present_retained(hosted, scene, fonts, target, true, before_present);
        }

        let resized = scene.set_size(size);
        if !force_repaint && !resized {
            return Ok(PresentationStep::NoPresent(DrawStatus::Complete));
        }
        self.present_retained(hosted, scene, fonts, target, false, before_present)
    }

    #[allow(clippy::too_many_arguments)]
    fn present_fresh<T: RenderTarget>(
        &mut self,
        hosted: &mut BoxedHostedApp,
        scene: &mut FrameScene,
        fonts: &mut Fonts,
        target: &mut T,
        gen_id: u64,
        force_repaint: bool,
        before_present: impl FnOnce(),
    ) -> Result<PresentationStep, DesktopError> {
        if force_repaint {
            target.expose()?;
        }
        let render_result = {
            let rendered_scene = scene.scene().ok_or(RenderError::NothingDrawn)?;
            target.render(rendered_scene, fonts, before_present)
        };
        match render_result {
            Ok(Outcome::Presented) => {
                scene.submitted();
                self.unpresented = false;
                self.retained_repaint_pending = false;
                self.loss_recoveries = 0;
                hosted.presented(gen_id, PresentOutcome::Presented);
                Ok(PresentationStep::Presented {
                    continue_update: true,
                })
            }
            Ok(Outcome::Unchanged) => {
                scene.submitted();
                self.unpresented = false;
                self.retained_repaint_pending = false;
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

    fn present_retained<T: RenderTarget>(
        &mut self,
        hosted: &mut BoxedHostedApp,
        scene: &mut FrameScene,
        fonts: &mut Fonts,
        target: &mut T,
        continue_after: bool,
        before_present: impl FnOnce(),
    ) -> Result<PresentationStep, DesktopError> {
        if scene.scene().is_none() {
            self.retained_repaint_pending = false;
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
            let rendered_scene = scene.scene().ok_or(RenderError::NothingDrawn)?;
            target.render(rendered_scene, fonts, before_present)
        };
        match render_result {
            Ok(Outcome::Presented) => {
                scene.submitted();
                self.retained_repaint_pending = false;
                self.loss_recoveries = 0;
                Ok(PresentationStep::Presented {
                    continue_update: continue_after,
                })
            }
            Ok(Outcome::Unchanged) => {
                self.retained_repaint_pending = false;
                Ok(PresentationStep::NoPresent(if continue_after {
                    DrawStatus::Continue
                } else {
                    DrawStatus::Complete
                }))
            }
            Ok(Outcome::Skipped(Skip::ZeroSize | Skip::Occluded)) => {
                self.retained_repaint_pending = true;
                Ok(PresentationStep::NoPresent(if continue_after {
                    DrawStatus::Continue
                } else {
                    DrawStatus::Complete
                }))
            }
            Ok(Outcome::Skipped(Skip::Busy)) => {
                self.retained_repaint_pending = true;
                Ok(PresentationStep::NoPresent(DrawStatus::RetryAt(
                    Instant::now() + BUSY_RETRY_DELAY,
                )))
            }
            Err(err @ (RenderError::DeviceLost(_) | RenderError::Surface(_))) => {
                self.handle_loss(hosted, scene, target, err)
            }
            Err(err) => Err(DesktopError::Render(err)),
        }
    }

    fn handle_loss<T: RenderTarget>(
        &mut self,
        hosted: &mut BoxedHostedApp,
        scene: &mut FrameScene,
        target: &mut T,
        err: RenderError,
    ) -> Result<PresentationStep, DesktopError> {
        scene.mark_full_damage();
        target.reset_after_loss();
        self.retained_repaint_pending = true;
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

#[derive(Default)]
struct SharedGpuState {
    context: Option<GpuContext>,
    logged_adapter: bool,
}

impl SharedGpuState {
    fn ensure_target(&mut self, surface: &mut WindowSurfaceState) -> Result<(), DesktopError> {
        if let WindowSurfaceState::Unconfigured(handle) = surface {
            let window_target = if let Some(context) = &mut self.context {
                context.create_window_target(handle.clone())?
            } else {
                let (context, target) =
                    GpuContext::for_window(handle.clone(), AdapterChoice::System)?;
                if !self.logged_adapter
                    && let Some(adapter) = context.adapter()
                {
                    self.logged_adapter = true;
                    let _ = writeln!(
                        std::io::stderr().lock(),
                        "tui-lipan-desktop: {} adapter {:?} (driver {:?}, software {})",
                        adapter.backend,
                        adapter.name,
                        adapter.driver,
                        adapter.software
                    );
                }
                self.context = Some(context);
                target
            };
            *surface = WindowSurfaceState::Configured {
                handle: handle.clone(),
                target: Box::new(window_target),
            };
        }
        Ok(())
    }

    fn release_surface(&mut self, surface: WindowSurfaceState) {
        if let WindowSurfaceState::Configured { target, .. } = surface
            && let Some(context) = &mut self.context
        {
            context.release_target(*target);
        }
    }
}

enum WindowSurfaceState {
    Suspended,
    Unconfigured(SurfaceTarget),
    Configured {
        handle: SurfaceTarget,
        target: Box<WindowTarget>,
    },
}

struct SharedWindowTarget<'a> {
    shared: &'a mut SharedGpuState,
    surface: &'a mut WindowSurfaceState,
}

impl RenderTarget for SharedWindowTarget<'_> {
    fn expose(&mut self) -> Result<(), DesktopError> {
        self.shared.ensure_target(self.surface)?;
        match self.surface {
            WindowSurfaceState::Configured { target, .. } => {
                target.expose();
                Ok(())
            }
            WindowSurfaceState::Suspended | WindowSurfaceState::Unconfigured(_) => {
                Err(DesktopError::Render(RenderError::Surface(String::from(
                    "window surface is unavailable",
                ))))
            }
        }
    }

    fn render(
        &mut self,
        scene: &Scene,
        fonts: &mut Fonts,
        before_present: impl FnOnce(),
    ) -> Result<Outcome, RenderError> {
        if let Err(err) = self.shared.ensure_target(self.surface) {
            return match err {
                DesktopError::Render(err) => Err(err),
                other => Err(RenderError::Surface(other.to_string())),
            };
        }
        let Some(context) = &mut self.shared.context else {
            return Err(RenderError::Surface(String::from(
                "shared GPU context is unavailable",
            )));
        };
        let WindowSurfaceState::Configured { target, .. } = self.surface else {
            return Err(RenderError::Surface(String::from(
                "window surface is unavailable",
            )));
        };
        target.render(context, scene, fonts, before_present)
    }

    fn reset_after_loss(&mut self) {
        let prev = std::mem::replace(self.surface, WindowSurfaceState::Suspended);
        if let WindowSurfaceState::Configured { handle, target } = prev {
            if let Some(context) = &mut self.shared.context {
                context.release_target(*target);
            }
            *self.surface = WindowSurfaceState::Unconfigured(handle);
        } else {
            *self.surface = prev;
        }
    }
}

type InitialBuilder =
    Box<dyn FnOnce(HostProfile, Box<dyn HostServices>) -> Result<BoxedHostedApp, tui_lipan::Error>>;

struct InitialMount {
    shared_fonts: Rc<PooledFonts>,
    build: InitialBuilder,
    initial_logical_size: [f64; 2],
    cell_size_target: Option<[u16; 2]>,
}

struct PendingMount {
    shared_fonts: Rc<PooledFonts>,
    /// The opener's fonts, at its zoom.
    font: WindowFonts,
    request: WindowRequest,
    reply: Reply<HostWindowId>,
    initial_logical_size: [f64; 2],
    cell_size_target: Option<[u16; 2]>,
}

struct WindowEntry {
    shared_fonts: Rc<PooledFonts>,
    hosted: BoxedHostedApp,
    bridge: ServiceBridge,
    font: WindowFonts,
    scene: FrameScene,
    observed_palette: Palette,
    render_palette: Option<tui_lipan::style::HostTerminalColors>,
    font_scale: ScaleFactor,
    grid: [u16; 2],
    cell_pixels: [u32; 2],
    initial_logical_size: [f64; 2],
    /// Requested cell grid still honored on initial real-scale negotiation until the user/WM
    /// resizes the window.
    cell_size_target: Option<[u16; 2]>,
    last_requested_size: Option<[u32; 2]>,
    surface: WindowSurfaceState,
    presentation: PresentationDriver,
    input: InputAdapter,
    pending_key: Option<PendingKey>,
    /// Only while the app logs metrics.
    trace: Option<DisplayTrace>,
    is_primary: bool,
}

impl WindowEntry {
    fn effective_palette(&self) -> Palette {
        match self.render_palette {
            Some(colors) => Palette::from_host_colors(colors, &self.observed_palette),
            None => self.observed_palette.clone(),
        }
    }

    fn maybe_request_initial_cell_size(
        &mut self,
        viewport: Viewport,
        cell: PixelSize,
        scale_changed: bool,
        window: &mut WindowServices<'_>,
    ) {
        let Some([cols, rows]) = self.cell_size_target else {
            return;
        };
        let [left, top, right, bottom] = viewport.insets;
        let desired = [
            u32::from(cols)
                .saturating_mul(cell.width)
                .saturating_add(left)
                .saturating_add(right),
            u32::from(rows)
                .saturating_mul(cell.height)
                .saturating_add(top)
                .saturating_add(bottom),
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

    /// Log the pending key if the frame just drawn shows it, and forget it once a frame would.
    fn trace_key(
        &mut self,
        id: HostWindowId,
        metrics: &MetricsLog,
        step: PresentationStep,
        draw_at: Instant,
        pulled_frame: bool,
    ) {
        match step {
            PresentationStep::Presented { .. } => {
                if let Some(painted) = self.presentation.painted
                    && let WindowSurfaceState::Configured { target, .. } = &self.surface
                    && let Some(present) = target.present_timing()
                    && let Some(trace) = &mut self.trace
                    && let Some(key) = self.pending_key
                {
                    let steps = FrameSteps {
                        draw_at,
                        painted,
                        present,
                    };
                    metrics.record_key(id, trace, key, &steps);
                }
                // A repaint of the retained scene says nothing about the key.
                if pulled_frame {
                    self.pending_key = None;
                }
            }
            PresentationStep::NoPresent(DrawStatus::Continue) => self.pending_key = None,
            PresentationStep::NoPresent(_) => {}
        }
    }

    /// Republish the accessibility tree after a pulled frame, or after a change that drew nothing,
    /// such as an announcement.
    fn sync_accessibility(
        hosted: &mut BoxedHostedApp,
        window: &mut WindowServices<'_>,
        cell_pixels: [u32; 2],
        frame_pulled: bool,
    ) {
        let semantics_changed = hosted.take_semantics_changed();
        if window.accessibility_active()
            && (frame_pulled || semantics_changed || window.accessibility_needs_initial_tree())
        {
            window.update_accessibility(&hosted.semantics(), cell_pixels);
        }
    }
}

struct DesktopApp {
    initial_mount: Option<InitialMount>,
    pending_mounts: HashMap<HostWindowId, PendingMount>,
    windows: HashMap<HostWindowId, WindowEntry>,
    live_windows: Rc<RefCell<HashSet<HostWindowId>>>,
    fonts: FontPool,
    shared_gpu: SharedGpuState,
    gpu_warmup: Warmup,
    options: DesktopOptions,
    background_opacity: f32,
    system_color_scheme: Option<ColorScheme>,
    text_scale: f64,
    capture_done: bool,
    capture_deadline: Option<Instant>,
    capture_exit_pending: bool,
    metrics: MetricsLog,
}

impl DesktopApp {
    fn effective_color_scheme(&self) -> Option<ColorScheme> {
        self.options.theme.or(self.system_color_scheme)
    }

    fn effective_font_scale(&self, display_scale: f64) -> ScaleFactor {
        ScaleFactor(display_scale * self.text_scale)
    }

    fn set_text_scale(&mut self, scale: f64) -> bool {
        if !scale.is_finite() || scale <= 0.0 || self.text_scale.to_bits() == scale.to_bits() {
            return false;
        }
        self.text_scale = scale;
        true
    }

    fn apply_text_scale_inputs(&mut self, input: &[Input]) {
        for event in input {
            if let Input::TextScaleChanged(scale) = *event {
                self.set_text_scale(scale);
            }
        }
    }

    fn shared_fonts_for_window(&mut self, id: HostWindowId) -> Rc<PooledFonts> {
        self.windows
            .get(&id)
            .map(|entry| &entry.shared_fonts)
            .or_else(|| {
                self.pending_mounts
                    .get(&id)
                    .map(|pending| &pending.shared_fonts)
            })
            .or_else(|| {
                self.initial_mount
                    .as_ref()
                    .map(|initial| &initial.shared_fonts)
            })
            .map_or_else(|| self.fonts.latest(), Rc::clone)
    }

    fn execute_window_ops(
        &mut self,
        ops: Vec<WindowOp>,
        window: &mut WindowServices<'_>,
    ) -> Result<(), DesktopError> {
        for op in ops {
            match op {
                WindowOp::Open { request, reply } => {
                    let shared_fonts = self.fonts.latest();
                    let scale = self.effective_font_scale(1.0);
                    let (font, cell) = {
                        let shared = shared_fonts.at_scale(scale)?;
                        // A window opens at the zoom of the window that asked for it.
                        let mut font = match self.windows.get(&window.id()) {
                            Some(opener) => {
                                opener.font.inherited(&self.options.font, &shared, scale)?
                            }
                            None => WindowFonts::default(),
                        };
                        let cell = match font.at_scale(scale, false)? {
                            Some(fonts) => fonts.metrics().cell,
                            None => shared.metrics().cell,
                        };
                        (font, cell)
                    };
                    let size_spec = match request.size {
                        Some(WindowSizeHint::Cells { columns, rows }) => {
                            WindowSize::Cells { columns, rows }
                        }
                        Some(WindowSizeHint::Logical { width, height }) => {
                            WindowSize::Logical { width, height }
                        }
                        None => self.options.size,
                    };
                    let (logical_size, cell_size_target) =
                        resolve_window_size(size_spec, cell, self.options.window_padding);
                    let win_opts = WindowOptions {
                        activation_token: None,
                        app_id: self.options.app_id.clone(),
                        title: request
                            .title
                            .clone()
                            .unwrap_or_else(|| self.options.title.clone()),
                        logical_size,
                        window_padding: self.options.window_padding,
                        theme: self.options.theme,
                        transparent: self.background_opacity < 1.0,
                        macos_option_as_alt: self.options.macos_option_as_alt,
                        macos_titlebar: self.options.macos_titlebar,
                        icon: self.options.icon.clone(),
                        at_pointer: request.at_pointer,
                    };
                    let new_id = window.open_window(win_opts);
                    self.pending_mounts.insert(
                        new_id,
                        PendingMount {
                            shared_fonts,
                            font,
                            request,
                            reply,
                            initial_logical_size: logical_size,
                            cell_size_target,
                        },
                    );
                }
                WindowOp::Focus(id) => window.focus_window(id),
                WindowOp::Close(id) => window.close_window(id),
                WindowOp::DragAndDrop(command) => window.drag_and_drop(command),
                WindowOp::DragLabel {
                    client_id,
                    image,
                    text,
                    scale,
                    opaque,
                } => {
                    if let Some(command) = self.drag_label(window, image, &text, scale, opaque)? {
                        window.drag_and_drop(tui_lipan::dnd::TaggedCommand { client_id, command });
                    }
                }
            }
        }
        Ok(())
    }

    /// Draw a text drag image with `window`'s fonts and colors, as the pixels to send on.
    fn drag_label(
        &mut self,
        window: &WindowServices<'_>,
        image: u32,
        text: &str,
        (numerator, denominator): (u32, u32),
        opaque: bool,
    ) -> Result<Option<tui_lipan::dnd::ProgramCommand>, DesktopError> {
        let relative = if numerator == 0 || denominator == 0 {
            1.0
        } else {
            (f64::from(numerator) / f64::from(denominator)).clamp(0.25, 4.0)
        };
        let id = window.id();
        let fonts = self.shared_fonts_for_window(id);
        let palette = self.windows.get(&id).map_or_else(
            || self.options.palette.resolve(window.color_scheme()),
            |entry| entry.scene.palette().clone(),
        );
        let scale = self.effective_font_scale(window.viewport().scale);
        let mut fonts = fonts.at_scale(ScaleFactor(scale.0 * relative))?;
        let Some(label) = crate::drag_label::render(&mut fonts, text, &palette, opaque) else {
            return Ok(None);
        };
        Ok(Some(tui_lipan::dnd::ProgramCommand::PresentImage {
            image,
            format: tui_lipan::dnd::DragImageFormat::Rgba,
            width: label.width,
            height: label.height,
            opacity: 1024,
            bytes: label.pixels,
            end: true,
        }))
    }

    fn apply_font_requests(&mut self, id: HostWindowId) -> Result<bool, DesktopError> {
        let Some(entry) = self.windows.get_mut(&id) else {
            return Ok(false);
        };
        let requests = entry.bridge.take_font_requests();
        if requests.is_empty() {
            return Ok(false);
        }
        let scale = entry.font_scale;
        let system_fonts = self.fonts.system_fonts.clone();
        let shared = entry.shared_fonts.at_scale(scale)?;
        let default = &self.options.font;
        let mut changed = false;
        for request in requests {
            match request {
                FontRequest::Set(font, reply) => {
                    let result = entry.font.set_base(
                        font_config(font),
                        default,
                        &shared,
                        &system_fonts,
                        scale,
                    );
                    match result {
                        Ok((updated, missing)) => {
                            changed |= updated;
                            reply.answer(Ok(missing));
                        }
                        Err(error) => {
                            reply.answer(Err(HostServiceError::Failed(error.to_string())));
                        }
                    }
                }
                FontRequest::Zoom(zoom) => {
                    changed |= entry.font.zoom(zoom, default, &shared, scale)?;
                }
            }
        }
        if changed {
            entry.cell_size_target = None;
            entry.scene.invalidate();
            entry.presentation.set_frame_ready(false);
            entry.hosted.request_redraw();
        }
        Ok(changed)
    }

    fn apply_appearance_requests(
        &mut self,
        id: HostWindowId,
        window: &mut WindowServices<'_>,
    ) -> Result<bool, DesktopError> {
        let Some(entry) = self.windows.get_mut(&id) else {
            return Ok(false);
        };
        let requests = entry.bridge.take_appearance_requests();
        if requests.is_empty() {
            return Ok(false);
        }
        let mut changed = false;
        let mut viewport_changed = false;
        for request in requests {
            match request {
                AppearanceRequest::BackgroundOpacity(opacity) => {
                    let opacity = if opacity.is_finite() {
                        opacity.clamp(0.0, 1.0)
                    } else {
                        1.0
                    };
                    if entry.scene.set_background_opacity(opacity) {
                        window.set_transparent(opacity < 1.0);
                        changed = true;
                    }
                }
                AppearanceRequest::WindowPadding(padding) => {
                    let prev = window.viewport();
                    let next = window.set_window_padding(padding);
                    if next != prev {
                        entry.cell_size_target = None;
                        viewport_changed = true;
                        changed = true;
                    }
                }
                AppearanceRequest::RenderPalette(palette) => {
                    entry.render_palette = palette;
                    let effective = entry.effective_palette();
                    if entry.scene.set_palette(effective) {
                        window.set_chrome_background(entry.scene.palette().background);
                        changed = true;
                    }
                }
            }
        }
        if changed {
            entry.scene.invalidate();
            entry.presentation.set_frame_ready(false);
            entry.hosted.request_redraw();
        }
        if viewport_changed {
            self.sync_viewport(id, window.viewport(), window)?;
        }
        Ok(changed)
    }

    fn sync_viewport(
        &mut self,
        id: HostWindowId,
        viewport: Viewport,
        window: &mut WindowServices<'_>,
    ) -> Result<(), DesktopError> {
        let font_scale = self.effective_font_scale(viewport.scale);
        let Some(entry) = self.windows.get_mut(&id) else {
            return Ok(());
        };
        let scale_changed = entry.font_scale != font_scale;
        let cell = match entry.font.at_scale(font_scale, scale_changed)? {
            Some(fonts) => fonts.metrics().cell,
            None => entry.shared_fonts.at_scale(font_scale)?.metrics().cell,
        };
        if scale_changed {
            entry.font_scale = font_scale;
            entry.scene.invalidate();
            entry.hosted.request_redraw();
        }
        entry.maybe_request_initial_cell_size(viewport, cell, scale_changed, window);
        let origin = viewport.content_origin();
        let origin_changed = entry.scene.set_content_origin(origin);
        entry.input.set_content_origin(origin);
        entry.input.set_window_size(viewport.physical_size);
        if origin_changed {
            WindowEntry::sync_accessibility(&mut entry.hosted, window, entry.cell_pixels, true);
        }
        let cell_pixels = [cell.width, cell.height];
        let grid = grid_for_pixels(viewport.content_size(), cell_pixels);
        if grid != entry.grid || cell_pixels != entry.cell_pixels {
            entry.grid = grid;
            entry.cell_pixels = cell_pixels;
            if entry.is_primary
                && let Some(capture) = &self.options.capture
                && !self.capture_done
                && !capture.delay.is_zero()
                && self.capture_deadline.is_some()
            {
                self.capture_deadline = Some(Instant::now() + capture.delay);
            }
            entry
                .hosted
                .dispatch(HostEvent::Resize(host_resize(grid, cell_pixels)));
        }
        Ok(())
    }

    fn handle_color_scheme_change(&mut self, id: HostWindowId, system_scheme: Option<ColorScheme>) {
        self.system_color_scheme = system_scheme;
        let effective = self.effective_color_scheme();
        let next_observed = self.options.palette.resolve(effective);
        let Some(entry) = self.windows.get_mut(&id) else {
            return;
        };
        entry.bridge.set_color_scheme(effective);
        if let Some(scheme) = effective {
            entry
                .hosted
                .dispatch(HostEvent::ColorScheme(to_host_color_scheme(scheme)));
        }
        if entry.observed_palette != next_observed {
            entry.observed_palette = next_observed;
            entry.bridge.set_palette(&entry.observed_palette);
            entry
                .hosted
                .dispatch(HostEvent::Palette(entry.observed_palette.to_host_colors()));
            // Update the renderer only when it follows the observed palette (or when policy flags
            // such as `bold_is_bright` changed). An explicit app render palette stays intact.
            let next_effective = entry.effective_palette();
            entry.scene.set_palette(next_effective);
        }
    }

    fn capture_if_armed(&mut self, id: HostWindowId) -> Result<(), DesktopError> {
        if self.capture_done {
            return Ok(());
        }
        let Some(capture) = &self.options.capture else {
            return Ok(());
        };
        if !self.windows.get(&id).is_some_and(|e| e.is_primary) {
            return Ok(());
        }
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
        self.write_capture_now(id)
    }

    fn write_capture_now(&mut self, id: HostWindowId) -> Result<(), DesktopError> {
        if self.capture_done {
            return Ok(());
        }
        let Some(capture) = &self.options.capture else {
            return Ok(());
        };
        let Some(context) = &self.shared_gpu.context else {
            return Ok(());
        };
        let Some(entry) = self.windows.get(&id) else {
            return Ok(());
        };
        let WindowSurfaceState::Configured { target, .. } = &entry.surface else {
            return Ok(());
        };
        let png = target
            .pixels(context)?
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
    fn schedule_from_wait(
        &mut self,
        id: HostWindowId,
        wait: Wait,
        is_primary: bool,
    ) -> Result<Schedule, DesktopError> {
        if let WarmupStatus::Failed(detail) = self.gpu_warmup.status() {
            return Err(DesktopError::Render(RenderError::Internal(detail)));
        }
        let capture_deadline = (is_primary && !self.capture_done)
            .then_some(self.capture_deadline)
            .flatten();
        let Some(entry) = self.windows.get_mut(&id) else {
            return Ok(Schedule::Wait);
        };
        Ok(match wait {
            Wait::Exit => {
                entry.presentation.set_frame_ready(false);
                Schedule::Close
            }
            Wait::Now => {
                entry.presentation.set_frame_ready(true);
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
                entry.presentation.set_frame_ready(false);
                let next = capture_deadline.map_or(deadline, |cap| cap.min(deadline));
                Schedule::UpdateAt(next)
            }
            Wait::Idle => {
                entry.presentation.set_frame_ready(false);
                entry.pending_key = None;
                capture_deadline.map_or(Schedule::Wait, Schedule::UpdateAt)
            }
        })
    }

    fn mount_window_app(
        &mut self,
        id: HostWindowId,
        profile: HostProfile,
        bridge: &ServiceBridge,
        window: &mut WindowServices<'_>,
    ) -> Result<Option<MountedWindow>, DesktopError> {
        if let Some(pending) = self.pending_mounts.remove(&id) {
            match pending
                .request
                .mount(profile, Box::new(bridge.host_services()))
            {
                Some(Ok(hosted)) => Ok(Some(MountedWindow {
                    hosted,
                    initial_logical_size: pending.initial_logical_size,
                    cell_size_target: pending.cell_size_target,
                    is_primary: false,
                    reply: Some(pending.reply),
                })),
                Some(Err(err)) => {
                    pending
                        .reply
                        .answer(Err(HostServiceError::Failed(err.to_string())));
                    window.close_window(id);
                    Ok(None)
                }
                None => {
                    pending.reply.answer(Err(HostServiceError::Unsupported));
                    window.close_window(id);
                    Ok(None)
                }
            }
        } else if let Some(initial) = self.initial_mount.take() {
            let hosted = (initial.build)(profile, Box::new(bridge.host_services()))?;
            Ok(Some(MountedWindow {
                hosted,
                initial_logical_size: initial.initial_logical_size,
                cell_size_target: initial.cell_size_target,
                is_primary: true,
                reply: None,
            }))
        } else {
            Ok(None)
        }
    }
}

struct MountedWindow {
    hosted: BoxedHostedApp,
    initial_logical_size: [f64; 2],
    cell_size_target: Option<[u16; 2]>,
    is_primary: bool,
    reply: Option<Reply<HostWindowId>>,
}

impl WindowApp for DesktopApp {
    type Error = DesktopError;

    fn accepts_open_documents(&self) -> bool {
        self.options.open_documents.is_some()
    }

    fn open_documents(&mut self, paths: Vec<PathBuf>) {
        if let Some(handler) = &self.options.open_documents {
            (handler.0)(paths);
        }
    }

    fn window_opened(
        &mut self,
        id: HostWindowId,
        target: SurfaceTarget,
        window: &mut WindowServices<'_>,
        waker: Waker,
    ) -> Result<(), DesktopError> {
        let viewport = window.viewport();
        if let Some(scheme) = window.color_scheme() {
            self.system_color_scheme = Some(scheme);
        }

        let font_scale = self.effective_font_scale(viewport.scale);
        let shared_fonts = self.shared_fonts_for_window(id);
        let mut font = self
            .pending_mounts
            .get_mut(&id)
            .map(|pending| std::mem::take(&mut pending.font))
            .unwrap_or_default();
        let cell = match font.at_scale(font_scale, true)? {
            Some(fonts) => fonts.metrics().cell,
            None => shared_fonts.at_scale(font_scale)?.metrics().cell,
        };
        let effective_scheme = self.effective_color_scheme();
        let observed_palette = self.options.palette.resolve(effective_scheme);
        let mut scene = FrameScene::new(observed_palette.clone());
        scene.set_background_opacity(self.background_opacity);
        scene.set_translucent_cells(self.options.translucent_cells);
        scene.set_content_origin(viewport.content_origin());
        window.set_chrome_background(scene.palette().background);

        let cell_pixels = [cell.width, cell.height];
        let grid = grid_for_pixels(viewport.content_size(), cell_pixels);

        if matches!(self.gpu_warmup.status(), WarmupStatus::Pending) {
            let wake_gpu = waker.clone();
            self.gpu_warmup.on_ready(move || {
                let _ = wake_gpu.wake();
            });
        }

        let bridge = ServiceBridge::new(
            Some(id),
            Some(window.clipboard_handle()),
            Rc::clone(&self.live_windows),
            effective_scheme,
            scene.palette(),
        );
        bridge.set_drag_and_drop(window.drag_and_drop_supported());
        let profile = desktop_profile(
            grid,
            cell,
            effective_scheme,
            scene.palette(),
            #[cfg(feature = "native-render")]
            self.options.native_rendering,
            #[cfg(feature = "native-render")]
            self.options.native_text,
            #[cfg(feature = "native-render")]
            self.options.native_paragraphs,
        );

        let Some(mut mounted) = self.mount_window_app(id, profile, &bridge, window)? else {
            if let Some(entry) = self.windows.get_mut(&id) {
                entry.surface = WindowSurfaceState::Unconfigured(target);
                entry.scene.mark_full_damage();
                entry.hosted.set_waker(wake_with(waker));
                // The next update synchronizes the viewport with this window's current fonts.
            }
            return Ok(());
        };

        mounted.hosted.set_waker(wake_with(waker));

        self.live_windows.borrow_mut().insert(id);
        let ops = bridge.flush(window, cell_pixels);

        let mut input = InputAdapter::default();
        input.set_content_origin(viewport.content_origin());
        input.set_window_size(viewport.physical_size);
        let mut entry = WindowEntry {
            shared_fonts,
            hosted: mounted.hosted,
            bridge,
            font,
            scene,
            observed_palette,
            render_palette: None,
            font_scale,
            grid,
            cell_pixels,
            initial_logical_size: mounted.initial_logical_size,
            cell_size_target: mounted.cell_size_target,
            last_requested_size: None,
            surface: WindowSurfaceState::Unconfigured(target),
            presentation: PresentationDriver::default(),
            input,
            pending_key: None,
            trace: (self.metrics.is_enabled())
                .then(|| DisplayTrace::new(window.presentation_feedback())),
            is_primary: mounted.is_primary,
        };
        entry.maybe_request_initial_cell_size(
            viewport,
            cell,
            font_scale != ScaleFactor(1.0),
            window,
        );
        self.windows.insert(id, entry);

        if let Some(reply) = mounted.reply {
            reply.answer(Ok(id));
        }
        self.apply_appearance_requests(id, window)?;
        self.execute_window_ops(ops, window)?;
        Ok(())
    }

    fn window_open_failed(&mut self, id: HostWindowId, error: String) {
        if let Some(pending) = self.pending_mounts.remove(&id) {
            pending.reply.answer(Err(HostServiceError::Failed(error)));
        }
    }

    fn window_closed(&mut self, id: HostWindowId) {
        self.live_windows.borrow_mut().remove(&id);
        if let Some(pending) = self.pending_mounts.remove(&id) {
            pending
                .reply
                .answer(Err(HostServiceError::Failed(String::from(
                    "window closed before mounting",
                ))));
        }
        if let Some(entry) = self.windows.remove(&id) {
            self.shared_gpu.release_surface(entry.surface);
        }
    }

    fn before_wait(&mut self) {
        for (id, entry) in &mut self.windows {
            if let Some(trace) = &mut entry.trace {
                self.metrics.record_visible(*id, trace);
            }
        }
    }

    fn suspend(&mut self) {
        for entry in self.windows.values_mut() {
            let surface = std::mem::replace(&mut entry.surface, WindowSurfaceState::Suspended);
            self.shared_gpu.release_surface(surface);
            entry
                .presentation
                .on_suspend(&mut entry.hosted, &mut entry.scene);
        }
        self.shared_gpu.context = None;
    }

    fn update(
        &mut self,
        id: HostWindowId,
        mut update: Update<'_>,
    ) -> Result<Schedule, DesktopError> {
        if self.capture_exit_pending {
            return Ok(Schedule::Exit);
        }
        self.apply_text_scale_inputs(update.input);
        self.sync_viewport(id, update.viewport, &mut update.window)?;

        let mut color_scheme_update = None;
        let mut host_events = Vec::with_capacity(update.input.len());
        {
            let Some(entry) = self.windows.get_mut(&id) else {
                return Ok(Schedule::Wait);
            };
            if let Some(key_at) = update.first_key_at
                && entry.pending_key.is_none()
            {
                entry.pending_key = Some(PendingKey::new(key_at, update.now));
            }
            for event in update.input {
                match event {
                    Input::ColorSchemeChanged(scheme) => {
                        color_scheme_update = Some(*scheme);
                    }
                    Input::Focused(focused) => {
                        entry.scene.set_focused(*focused);
                    }
                    Input::Clipboard(clip_event) => {
                        entry.bridge.handle_clipboard_event(clip_event);
                    }
                    Input::UrlOpened(url_event) => {
                        entry.bridge.handle_url_event(url_event);
                    }
                    Input::Notification(notif_event) => {
                        entry.bridge.handle_notification_event(notif_event);
                    }
                    _ => {}
                }
                entry
                    .input
                    .translate(event, entry.cell_pixels, entry.grid, &mut host_events);
            }
        }

        if let Some(scheme) = color_scheme_update {
            self.handle_color_scheme_change(id, scheme);
        }

        let (wait, ops, is_primary) = {
            let Some(entry) = self.windows.get_mut(&id) else {
                return Ok(Schedule::Wait);
            };
            for event in host_events {
                #[cfg(feature = "native-render")]
                let event = entry.scene.remap_pointer(event);
                entry.hosted.dispatch(event);
            }
            let wait = entry.hosted.advance()?;
            if let Some(key) = &mut entry.pending_key {
                key.updated();
            }
            let ops = entry.bridge.flush(&mut update.window, entry.cell_pixels);
            WindowEntry::sync_accessibility(
                &mut entry.hosted,
                &mut update.window,
                entry.cell_pixels,
                false,
            );
            (wait, ops, entry.is_primary)
        };

        self.execute_window_ops(ops, &mut update.window)?;

        let font_changed = !matches!(wait, Wait::Exit) && self.apply_font_requests(id)?;
        let appearance_changed = !matches!(wait, Wait::Exit)
            && self.apply_appearance_requests(id, &mut update.window)?;
        let wait = if font_changed || appearance_changed {
            if font_changed {
                self.sync_viewport(id, update.window.viewport(), &mut update.window)?;
            }
            let Some(entry) = self.windows.get_mut(&id) else {
                return Ok(Schedule::Wait);
            };
            entry.hosted.advance()?
        } else {
            wait
        };

        if is_primary
            && let Some(deadline) = self.capture_deadline
            && !self.capture_done
            && update.now >= deadline
        {
            self.write_capture_now(id)?;
            if self.capture_exit_pending {
                return Ok(Schedule::Exit);
            }
        }

        self.schedule_from_wait(id, wait, is_primary)
    }

    fn draw(
        &mut self,
        id: HostWindowId,
        viewport: Viewport,
        exposed: bool,
        window: &mut WindowServices<'_>,
        before_present: impl FnOnce(),
    ) -> Result<DrawStatus, DesktopError> {
        let draw_at = Instant::now();
        match self.gpu_warmup.status() {
            WarmupStatus::Ready => {}
            WarmupStatus::Pending => return Ok(DrawStatus::Complete),
            WarmupStatus::Failed(detail) => {
                return Err(DesktopError::Render(RenderError::Internal(detail)));
            }
        }

        let font_scale = match self.windows.get(&id) {
            Some(entry) => entry.font_scale,
            None => return Ok(DrawStatus::Complete),
        };
        let size = PixelSize {
            width: viewport.physical_size[0],
            height: viewport.physical_size[1],
        };

        let mut flushed_ops = Vec::new();
        let (step, grid, pulled_frame) = {
            let Some(entry) = self.windows.get_mut(&id) else {
                return Ok(DrawStatus::Complete);
            };
            let mut shared;
            let fonts = if let Some(fonts) = entry.font.at_scale(font_scale, false)? {
                fonts
            } else {
                shared = entry.shared_fonts.at_scale(font_scale)?;
                &mut *shared
            };
            let bridge = &entry.bridge;
            let cell_pixels = entry.cell_pixels;
            let mut pulled_frame = false;
            let mut render_target = SharedWindowTarget {
                shared: &mut self.shared_gpu,
                surface: &mut entry.surface,
            };
            let trace = &mut entry.trace;
            let step = entry.presentation.draw(
                &mut entry.hosted,
                &mut entry.scene,
                fonts,
                &mut render_target,
                size,
                exposed,
                || {
                    if let Some(trace) = trace {
                        trace.before_present();
                    }
                    before_present();
                },
                || {
                    pulled_frame = true;
                    flushed_ops.extend(bridge.flush(window, cell_pixels));
                },
            )?;
            if let Some(scene) = entry.scene.scene() {
                let [r, g, b, _] = scene.background.0;
                window.set_chrome_background([r, g, b]);
            }
            WindowEntry::sync_accessibility(&mut entry.hosted, window, cell_pixels, pulled_frame);
            (step, entry.grid, pulled_frame)
        };
        if let Some(entry) = self.windows.get_mut(&id) {
            entry.trace_key(id, &self.metrics, step, draw_at, pulled_frame);
        }

        if !flushed_ops.is_empty() {
            self.execute_window_ops(flushed_ops, window)?;
        }

        match step {
            PresentationStep::Presented { continue_update } => {
                self.metrics.record_present(id, viewport, grid);
                self.capture_if_armed(id)?;
                Ok(if continue_update || self.capture_exit_pending {
                    DrawStatus::Continue
                } else {
                    DrawStatus::Complete
                })
            }
            PresentationStep::NoPresent(status) => Ok(status),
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

/// A hosted app's wake callback that wakes its window.
fn wake_with(waker: Waker) -> Arc<dyn Fn() + Send + Sync> {
    Arc::new(move || {
        let _ = waker.wake();
    })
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
            VStack::new()
                .child(Text::new("Hello desktop"))
                .child(
                    DocumentView::new("This short paragraph wraps onto another line.")
                        .scrollbar(false),
                )
                .into()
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
        seen_sizes: Vec<PixelSize>,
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
                seen_sizes: Vec::new(),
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
            self.seen_sizes.push(scene.size);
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
        test_fonts_with(FontConfig::default(), ScaleFactor(1.0))
    }

    fn test_fonts_with(config: FontConfig, scale: ScaleFactor) -> Fonts {
        Fonts::with_font_data(
            config,
            scale,
            [include_bytes!("../../text/tests/fonts/JetBrainsMono-Regular.ttf").to_vec()],
        )
        .expect("embedded font")
    }

    fn make_hosted() -> (BoxedHostedApp, FrameScene, Fonts, PixelSize) {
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
        let hosted = BoxedHostedApp::from(
            HostedApp::new(App::new(), CounterApp, (), profile, ()).expect("hosted"),
        );
        let size = PixelSize {
            width: 20 * cell.width,
            height: 4 * cell.height,
        };
        (hosted, FrameScene::new(Palette::default()), fonts, size)
    }

    fn send_plus(hosted: &mut BoxedHostedApp) {
        hosted.advance_clock(Duration::from_millis(50));
        hosted.dispatch(HostEvent::Key(KeyEvent::new(
            KeyCode::Char('+'),
            KeyMods::NONE,
        )));
    }

    #[cfg(feature = "native-render")]
    #[test]
    fn document_reflow_is_independent_of_label_shaping_and_pointer_mapping() {
        use tui_lipan::host::{HostPointer, HostPointerKind};
        use tui_lipan_desktop_render::PrimitiveInk;
        use tui_lipan_desktop_text::LogicalPx;

        // Compact line spacing makes the shaped label narrower than its grid fallback.
        let mut fonts = test_fonts_with(
            FontConfig {
                adjust_cell_height: LogicalPx(-6.0),
                ..FontConfig::default()
            },
            ScaleFactor(1.0),
        );
        let cell = fonts.metrics().cell;
        let size = PixelSize {
            width: 24 * cell.width,
            height: 4 * cell.height,
        };
        let defaults = DesktopOptions::default();
        let prose = defaults.clone().with_native_paragraphs(true);
        let both = prose.clone().with_native_text(true);
        for (options, native, reflow) in [
            (defaults.clone(), false, false),
            (prose, false, true),
            (defaults.with_native_text(true), true, false),
            (both.clone(), true, true),
            (both.with_native_rendering(false), false, false),
        ] {
            let mut scene = FrameScene::new(Palette::default());
            let mut profile = desktop_profile(
                [24, 4],
                cell,
                options.theme,
                scene.palette(),
                options.native_rendering,
                options.native_text,
                options.native_paragraphs,
            );
            profile.clock = ClockMode::Controlled;
            let mut hosted = HostedApp::new(App::new(), HelloApp, (), profile, ()).expect("host");
            hosted.advance().expect("advance");
            let frame = hosted.frame().expect("frame").expect("present");
            assert_eq!(!frame.surfaces[0].paragraphs.is_empty(), reflow);
            scene.update(&mut fonts, &frame, size);
            let surface = &scene.scene().expect("scene").surfaces[0];
            let label = surface.primitives.iter().find_map(|op| match &op.ink {
                PrimitiveInk::Text { row: 0, glyphs, .. } => Some(glyphs),
                _ => None,
            });
            if !native {
                assert!(label.is_none());
                assert!(!surface.rows[0].glyphs.is_empty());
                continue;
            }

            assert!(surface.rows[0].glyphs.is_empty());
            let glyphs = label.expect("expected shaped label");
            // Click the final 'p' in "Hello desktop" at its actual pixel position.
            let last = &glyphs.last().expect("last glyph").placed;
            assert!(last.column < 12);
            let mut pointer = HostPointer::new(HostPointerKind::Moved, last.column, 0);
            pointer.sub_cell = Some((u16::try_from(last.offset.x + 2).expect("glyph offset"), 1));
            let HostEvent::Pointer(mapped) = scene.remap_pointer(HostEvent::Pointer(pointer))
            else {
                panic!("expected pointer")
            };
            assert_eq!(mapped.column, 12);
        }
    }

    #[cfg(feature = "native-render")]
    #[test]
    fn reflow_routes_the_last_glyph_to_its_original_row_after_present() {
        use HostPointerKind::{Down, Drag, Up};
        use std::{cell::RefCell, rc::Rc};
        use tui_lipan::Update;
        use tui_lipan::core::event::MouseButton;
        use tui_lipan::host::{HostPointer, HostPointerKind};
        use tui_lipan_desktop_render::PrimitiveInk;
        use tui_lipan_desktop_text::LogicalPx;
        struct Prose(Rc<RefCell<String>>);
        impl Component for Prose {
            type Properties = ();
            type State = ();
            type Message = ();
            fn create_state(&self, (): &()) {}
            fn update(&mut self, (): (), _: &mut Context<Self>) -> Update {
                Update::none()
            }
            fn view(&self, _: &Context<Self>) -> Element {
                let text = self.0.clone();
                DocumentView::new("office cafe\u{301} end")
                    .scrollbar(false)
                    .on_select(Callback::new(move |e: tui_lipan::DocumentSelectEvent| {
                        *text.borrow_mut() = e.selected_text.to_string();
                    }))
                    .into()
            }
        }
        let mut fonts = test_fonts_with(
            FontConfig {
                adjust_cell_height: LogicalPx(-7.0),
                ..FontConfig::default()
            },
            ScaleFactor(1.0),
        );
        let cell = fonts.metrics().cell;
        let mut scene = FrameScene::new(Palette::default());
        let options = DesktopOptions::default().with_native_paragraphs(true);
        let profile = desktop_profile(
            [12, 3],
            cell,
            options.theme,
            scene.palette(),
            options.native_rendering,
            options.native_text,
            options.native_paragraphs,
        );
        let text = Rc::new(RefCell::new(String::new()));
        let mut hosted =
            HostedApp::new(App::new(), Prose(text.clone()), (), profile, ()).expect("host");
        hosted.advance().expect("advance");
        let frame = hosted.frame().expect("frame").expect("present");
        let size = PixelSize {
            width: 12 * cell.width,
            height: 3 * cell.height,
        };
        let cells = frame.surfaces[0].cells;
        assert_eq!(cells.cell(2, 1).expect("source").symbol(), "d");
        scene.update(&mut fonts, &frame, size);
        let generation = frame.generation;
        drop(frame);
        hosted.presented(generation, PresentOutcome::Presented);
        let surface = &scene.scene().expect("scene").surfaces[0];
        let last = surface
            .primitives
            .iter()
            .rev()
            .find_map(|op| match &op.ink {
                PrimitiveInk::Text { row, glyphs, .. } => Some((*row, &glyphs.last()?.placed)),
                _ => None,
            })
            .expect("shaped prose");
        assert_eq!(last.0, 0);
        let mut pointer = HostPointer::new(HostPointerKind::Moved, last.1.column, 0);
        pointer.sub_cell = Some((u16::try_from(last.1.offset.x + 1).expect("pixel"), 2));
        let HostEvent::Pointer(mapped) = scene.remap_pointer(HostEvent::Pointer(pointer)) else {
            panic!("expected pointer")
        };
        assert_eq!((mapped.column, mapped.row), (2, 1));
        assert_eq!(mapped.sub_cell.expect("pixel offset").1, 2);
        for kind in [
            Down(MouseButton::Left),
            Drag(MouseButton::Left),
            Up(MouseButton::Left),
        ] {
            let row = u16::from(!matches!(kind, Down(_)));
            let pointer = HostPointer::new(kind, 0, row);
            hosted.dispatch(scene.remap_pointer(HostEvent::Pointer(pointer)));
            hosted.advance().expect("dispatch selection");
        }
        assert_eq!(&*text.borrow(), "office cafe\u{301} end");
    }

    #[test]
    fn default_options_read_no_env_and_have_no_capture_or_metrics() {
        let opts = DesktopOptions::default();
        assert!(opts.capture.is_none());
        assert!(opts.metrics.is_none());
        assert_eq!(opts.window_padding, [0, 0]);
        assert_eq!(opts.translucent_cells, TranslucentCells::WindowBackground);
    }

    #[test]
    fn window_padding_expands_cell_window_size_and_preserves_grid() {
        let options = DesktopOptions::default().with_window_padding(16, 12);
        assert_eq!(options.window_padding, [16, 12]);

        let cell = PixelSize {
            width: 9,
            height: 20,
        };
        let (logical_size, target) = resolve_window_size(
            WindowSize::Cells {
                columns: 80,
                rows: 24,
            },
            cell,
            options.window_padding,
        );
        assert!((logical_size[0] - 752.0).abs() < 1e-12);
        assert!((logical_size[1] - 504.0).abs() < 1e-12);
        assert_eq!(target, Some([80, 24]));

        let (explicit_size, explicit_target) = resolve_window_size(
            WindowSize::Logical {
                width: 800.0,
                height: 600.0,
            },
            cell,
            options.window_padding,
        );
        assert!((explicit_size[0] - 800.0).abs() < 1e-12);
        assert!((explicit_size[1] - 600.0).abs() < 1e-12);
        assert_eq!(explicit_target, None);

        // At 1.5x scale, 16x12 logical padding becomes 24x18 physical insets on each side.
        let viewport = Viewport {
            physical_size: [720 + 48, 480 + 36],
            scale: 1.5,
            insets: [24, 18, 24, 18],
        };
        assert_eq!(grid_for_pixels(viewport.content_size(), [9, 20]), [80, 24]);
    }

    #[test]
    fn effective_font_scale_follows_portal_text_scale_and_ignores_invalid() {
        let options = DesktopOptions::default();
        let mut app = DesktopApp {
            initial_mount: None,
            pending_mounts: HashMap::new(),
            windows: HashMap::new(),
            live_windows: Rc::new(RefCell::new(HashSet::new())),
            fonts: FontPool::new(&options),
            shared_gpu: SharedGpuState::default(),
            gpu_warmup: Warmup::start(),
            options,
            background_opacity: 1.0,
            system_color_scheme: None,
            text_scale: 1.0,
            capture_done: false,
            capture_deadline: None,
            capture_exit_pending: false,
            metrics: MetricsLog::new(None, Instant::now()),
        };

        assert_eq!(app.effective_font_scale(1.0), ScaleFactor(1.0));
        assert_eq!(app.effective_font_scale(1.5), ScaleFactor(1.5));

        app.apply_text_scale_inputs(&[window::Input::TextScaleChanged(1.1818)]);
        assert!((app.effective_font_scale(1.0).0 - 1.1818).abs() < 1e-12);
        assert!((app.effective_font_scale(1.5).0 - (1.5 * 1.1818)).abs() < 1e-12);

        // Non-finite and non-positive values do not override the current text scale.
        app.apply_text_scale_inputs(&[
            window::Input::TextScaleChanged(0.0),
            window::Input::TextScaleChanged(-1.0),
            window::Input::TextScaleChanged(f64::NAN),
            window::Input::TextScaleChanged(f64::INFINITY),
        ]);
        assert!((app.effective_font_scale(1.0).0 - 1.1818).abs() < 1e-12);

        // TextScaleChanged is handled at the frontend level and emits no HostEvent.
        let mut adapter = InputAdapter::default();
        let mut out = Vec::new();
        adapter.translate(
            &window::Input::TextScaleChanged(1.1818),
            [10, 20],
            [80, 24],
            &mut out,
        );
        assert!(out.is_empty());

        // Fonts scaled by effective_font_scale grow cell metrics relative to 1.0.
        let base_cell = test_fonts().metrics().cell;
        let scaled_fonts = test_fonts_with(FontConfig::default(), app.effective_font_scale(1.0));
        let scaled_cell = scaled_fonts.metrics().cell;
        assert!(scaled_cell.width > base_cell.width);
        assert!(scaled_cell.height > base_cell.height);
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
    fn explicit_render_palette_stays_intact_across_observed_palette_changes() {
        let mut observed = Palette::dark();
        observed.bold_is_bright = true;
        let explicit = tui_lipan::HostTerminalColors::from_theme(&tui_lipan::Theme::nord())
            .expect("nord produces concrete host colors");

        // Explicit render palette overrides colors while preserving host policy flags.
        let mut scene = FrameScene::new(observed.clone());
        let effective_dark = Palette::from_host_colors(explicit, &observed);
        assert!(scene.set_palette(effective_dark.clone()));
        assert_eq!(scene.palette().background, [46, 52, 64]);
        assert!(scene.palette().bold_is_bright);

        // Switching observed OS palette from dark to light leaves the explicit theme intact.
        let mut observed_light = Palette::light();
        observed_light.bold_is_bright = true;
        let effective_after_os_switch = Palette::from_host_colors(explicit, &observed_light);
        assert_eq!(effective_after_os_switch, effective_dark);
        assert!(!scene.set_palette(effective_after_os_switch));

        // Clearing the explicit render palette reverts to the observed light palette.
        assert!(scene.set_palette(observed_light.clone()));
        assert_eq!(scene.palette(), &observed_light);
    }

    struct TestHarness {
        hosted: BoxedHostedApp,
        scene: FrameScene,
        fonts: Fonts,
        driver: PresentationDriver,
        target: FakeTarget,
        size: PixelSize,
    }

    impl TestHarness {
        fn new(
            outcomes: impl IntoIterator<Item = std::result::Result<Outcome, RenderError>>,
        ) -> Self {
            let (hosted, scene, fonts, size) = make_hosted();
            Self {
                hosted,
                scene,
                fonts,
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
                    &mut self.fonts,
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
    fn presentation_driver_resizes_retained_scene_and_retries_busy_expose() {
        let mut h = TestHarness::new([
            Ok(Outcome::Presented),
            Ok(Outcome::Presented),
            Ok(Outcome::Skipped(Skip::Busy)),
            Ok(Outcome::Presented),
        ]);

        // Initial frame presents at the exact cell-grid pixel size.
        let initial = h.size;
        assert_eq!(h.hosted.advance().expect("advance"), Wait::Now);
        h.driver.set_frame_ready(true);
        assert_eq!(
            h.draw(false),
            PresentationStep::Presented {
                continue_update: true
            }
        );
        assert_eq!(h.hosted.advance().expect("advance"), Wait::Idle);
        assert_eq!(h.target.seen_sizes, vec![initial]);

        // Sub-cell resize: the cell grid does not change so HostedApp stays idle, yet the
        // retained scene must immediately present at the new physical pixel size rather than
        // keeping the stale buffer dimensions until the next app frame.
        let subcell_a = PixelSize {
            width: initial.width + 5,
            height: initial.height + 7,
        };
        h.size = subcell_a;
        assert_eq!(
            h.draw(true),
            PresentationStep::Presented {
                continue_update: false
            }
        );
        assert_eq!(h.target.seen_sizes.last(), Some(&subcell_a));

        // If a retained resize/expose draw hits Busy, the retry arrives with exposed=false and
        // must still repaint the retained scene at the latest physical size.
        let subcell_b = PixelSize {
            width: initial.width + 2,
            height: initial.height + 3,
        };
        h.size = subcell_b;
        assert!(matches!(
            h.draw(true),
            PresentationStep::NoPresent(DrawStatus::RetryAt(_))
        ));
        assert_eq!(
            h.draw(false),
            PresentationStep::Presented {
                continue_update: false
            }
        );
        assert_eq!(h.target.seen_sizes.last(), Some(&subcell_b));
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

    #[derive(Default)]
    struct SharedCounter {
        value: u32,
        main_link: Option<Link<MainMsg>>,
    }

    #[derive(Clone, Debug)]
    enum MainMsg {
        Opened(tui_lipan::host::ServiceResult<HostWindowId>),
        Sync,
    }

    struct MainWindow {
        shared: Rc<RefCell<SharedCounter>>,
        detached: Option<HostWindowId>,
    }

    struct ChildWindow {
        shared: Rc<RefCell<SharedCounter>>,
    }

    impl Component for ChildWindow {
        type Message = ();
        type Properties = ();
        type State = ();

        fn create_state(&self, (): &()) {}

        fn update(&mut self, (): (), _ctx: &mut Context<Self>) -> tui_lipan::Update {
            tui_lipan::Update::none()
        }

        fn on_key(&mut self, key: KeyEvent, ctx: &mut Context<Self>) -> KeyUpdate {
            if key.code == KeyCode::Char('+') {
                let mut shared = self.shared.borrow_mut();
                shared.value += 1;
                if let Some(link) = &shared.main_link {
                    link.send(MainMsg::Sync);
                }
                return KeyUpdate::handled(tui_lipan::Update::render());
            }
            if key.code == KeyCode::Char('q') {
                ctx.quit();
                return KeyUpdate::handled(tui_lipan::Update::none());
            }
            KeyUpdate::unhandled(tui_lipan::Update::none())
        }

        fn view(&self, _ctx: &Context<Self>) -> Element {
            Text::new(format!("Child value={}", self.shared.borrow().value)).into()
        }
    }

    impl Component for MainWindow {
        type Message = MainMsg;
        type Properties = ();
        type State = ();

        fn create_state(&self, (): &()) {}

        fn init(&mut self, ctx: &mut Context<Self>) -> tui_lipan::Update {
            self.shared.borrow_mut().main_link = Some(ctx.link().clone());
            tui_lipan::Update::none()
        }

        fn update(&mut self, msg: MainMsg, _ctx: &mut Context<Self>) -> tui_lipan::Update {
            match msg {
                MainMsg::Opened(Ok(id)) => {
                    self.detached = Some(id);
                    tui_lipan::Update::render()
                }
                MainMsg::Opened(Err(_)) | MainMsg::Sync => tui_lipan::Update::render(),
            }
        }

        fn on_key(&mut self, key: KeyEvent, ctx: &mut Context<Self>) -> KeyUpdate {
            if key.code == KeyCode::Char('d') && self.detached.is_none() {
                let shared = Rc::clone(&self.shared);
                let request = WindowRequest::component(App::new(), ChildWindow { shared }, ())
                    .title("Detached")
                    .cells(24, 4);
                let _ = ctx
                    .host()
                    .open_window(request, ctx.link().callback(MainMsg::Opened));
                return KeyUpdate::handled(tui_lipan::Update::none());
            }
            KeyUpdate::unhandled(tui_lipan::Update::none())
        }

        fn view(&self, _ctx: &Context<Self>) -> Element {
            Text::new(format!(
                "Main value={} child={:?}",
                self.shared.borrow().value,
                self.detached
            ))
            .into()
        }
    }

    fn present_window(
        hosted: &mut BoxedHostedApp,
        scene: &mut FrameScene,
        target: &mut WindowTarget,
        gpu: &mut GpuContext,
        fonts: &mut Fonts,
        size: PixelSize,
    ) {
        assert_eq!(hosted.advance().expect("advance"), Wait::Now);
        let frame = hosted.frame().expect("frame").expect("frame");
        let gen_id = frame.generation;
        scene.update(fonts, &frame, size);
        drop(frame);
        assert_eq!(
            target
                .render(gpu, scene.scene().expect("scene"), fonts, || {})
                .expect("render"),
            Outcome::Presented
        );
        scene.submitted();
        hosted.presented(gen_id, PresentOutcome::Presented);
        assert_eq!(hosted.advance().expect("idle"), Wait::Idle);
    }

    fn send_char(hosted: &mut BoxedHostedApp, ch: char) {
        hosted.advance_clock(Duration::from_millis(50));
        hosted.dispatch(HostEvent::Key(KeyEvent::new(
            KeyCode::Char(ch),
            KeyMods::NONE,
        )));
    }

    fn controlled_profile(cell: PixelSize) -> HostProfile {
        let mut p = HostProfile::new(
            24,
            4,
            HostPixelSize {
                width: cell.width,
                height: cell.height,
            },
        );
        p.clock = ClockMode::Controlled;
        p
    }

    fn test_bridge(live: &Rc<RefCell<HashSet<HostWindowId>>>) -> ServiceBridge {
        ServiceBridge::new(
            None,
            None,
            Rc::clone(live),
            Some(ColorScheme::Dark),
            &Palette::dark(),
        )
    }

    #[test]
    fn multi_window_shared_state_and_shared_gpu_context_stay_idle_independently() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let mut fonts = test_fonts();
        let cell = fonts.metrics().cell;
        let size = PixelSize {
            width: 24 * cell.width,
            height: 4 * cell.height,
        };
        let shared = Rc::new(RefCell::new(SharedCounter::default()));
        let live = Rc::new(RefCell::new(HashSet::from([HostWindowId(1)])));
        let bridge1 = test_bridge(&live);
        let mut win1 = BoxedHostedApp::from(
            HostedApp::new(
                App::new(),
                MainWindow {
                    shared: Rc::clone(&shared),
                    detached: None,
                },
                (),
                controlled_profile(cell),
                bridge1.host_services(),
            )
            .expect("win1"),
        );
        let wakes1 = Arc::new(AtomicUsize::new(0));
        let wakes1_cb = Arc::clone(&wakes1);
        win1.set_waker(Arc::new(move || {
            wakes1_cb.fetch_add(1, Ordering::Relaxed);
        }));

        let mut gpu = GpuContext::offscreen(AdapterChoice::Software)
            .or_else(|_| GpuContext::offscreen(AdapterChoice::System))
            .expect("GPU");
        let (mut target1, mut scene1) = (
            gpu.create_offscreen_target(),
            FrameScene::new(Palette::default()),
        );
        present_window(
            &mut win1,
            &mut scene1,
            &mut target1,
            &mut gpu,
            &mut fonts,
            size,
        );

        // Press 'd' in window 1 to open window 2.
        send_char(&mut win1, 'd');
        let _ = win1.advance().expect("win1 open");
        let WindowOp::Open { request, reply } = bridge1
            .drain_window_ops_for_test()
            .into_iter()
            .next()
            .expect("open op")
        else {
            panic!("expected Open op");
        };

        let bridge2 = test_bridge(&live);
        let mut win2 = request
            .mount(controlled_profile(cell), Box::new(bridge2.host_services()))
            .expect("component factory")
            .expect("mount win2");
        live.borrow_mut().insert(HostWindowId(2));
        reply.answer(Ok(HostWindowId(2)));

        let (mut target2, mut scene2) = (
            gpu.create_offscreen_target(),
            FrameScene::new(Palette::default()),
        );
        present_window(
            &mut win1,
            &mut scene1,
            &mut target1,
            &mut gpu,
            &mut fonts,
            size,
        );
        present_window(
            &mut win2,
            &mut scene2,
            &mut target2,
            &mut gpu,
            &mut fonts,
            size,
        );

        // Press '+' in window 2 -> updates shared state and wakes window 1 via its Link.
        let wakes_before = wakes1.load(Ordering::Relaxed);
        send_char(&mut win2, '+');
        assert_eq!(win2.advance().expect("win2 +"), Wait::Now);
        assert_eq!(shared.borrow().value, 1);
        assert!(wakes1.load(Ordering::Relaxed) > wakes_before);
        assert_eq!(win1.advance().expect("win1 synced"), Wait::Now);

        // Press 'q' in window 2 -> window 2 exits while window 1 remains alive and renders.
        send_char(&mut win2, 'q');
        assert_eq!(win2.advance().expect("win2 quit"), Wait::Exit);
        gpu.release_target(target2);
        live.borrow_mut().remove(&HostWindowId(2));

        let f1_final = win1.frame().expect("f1 final").expect("f1 final");
        let row0: String = f1_final.surfaces[0]
            .cells
            .row(0)
            .filter(|c| !c.is_continuation())
            .map(|c| c.symbol())
            .collect();
        assert!(row0.contains("Main value=1"), "got: {row0:?}");
    }
}
