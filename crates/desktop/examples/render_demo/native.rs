use std::io;
use std::time::{Duration, Instant};

use thiserror::Error;
use tui_lipan::capture::CapturedFrame;
use tui_lipan_desktop::{CaptureScene, Palette};
use tui_lipan_desktop_render::{AdapterChoice, Outcome, RenderError, Renderer, Skip};
use tui_lipan_desktop_text::{FontConfig, FontError, Fonts, LogicalPx, PixelSize, ScaleFactor};
use tui_lipan_desktop_window::{
    self as window, ColorScheme, DrawStatus, Input, Schedule, SurfaceTarget, Update, Viewport,
    Waker, WindowApp, WindowOptions, WindowServices,
};

use crate::options::Options;
use crate::runtime::DemoRuntime;
use crate::sample::Appearance;

#[derive(Debug, Error)]
pub(crate) enum DemoError {
    #[error(transparent)]
    Fonts(#[from] FontError),
    #[error(transparent)]
    Runtime(#[from] tui_lipan::Error),
    #[error(transparent)]
    Render(#[from] RenderError),
    #[error(transparent)]
    Output(#[from] io::Error),
    #[error("the renderer has no window surface")]
    MissingSurface,
    #[error("requested font family is unavailable: {0}")]
    MissingFamily(String),
}

pub(crate) fn make_fonts(options: &Options, scale: ScaleFactor) -> Result<Fonts, DemoError> {
    let font = FontConfig {
        families: options.font_family.iter().cloned().collect(),
        size: LogicalPx(options.font_size),
        ..FontConfig::default()
    };
    let fonts = Fonts::new(font, scale)?;
    if let Some(family) = fonts.missing_families().first() {
        return Err(DemoError::MissingFamily(family.clone()));
    }
    Ok(fonts)
}

pub(crate) fn palette(appearance: Appearance) -> Palette {
    Palette {
        foreground: appearance.foreground(),
        background: appearance.background(),
        ..Palette::default()
    }
}

pub(crate) fn pixel_size(grid: [u16; 2], cell: PixelSize) -> PixelSize {
    PixelSize {
        width: u32::from(grid[0]).saturating_mul(cell.width),
        height: u32::from(grid[1]).saturating_mul(cell.height),
    }
}

pub(crate) fn run(options: &Options, fonts: Fonts) -> Result<(), window::WindowError<DemoError>> {
    let scale = ScaleFactor(1.0);
    let cell = fonts.metrics().cell;
    let size = pixel_size(options.grid, cell);
    let demo = NativeDemo {
        runtime: DemoRuntime::new(options.appearance, options.grid, cell),
        capture: CaptureScene::new(fonts, palette(options.appearance)),
        scale,
        frame: None,
        surface: Surface::Suspended,
    };
    let theme = match options.appearance {
        Appearance::Light => ColorScheme::Light,
        Appearance::Dark => ColorScheme::Dark,
    };
    window::run(
        WindowOptions {
            title: String::from("tui-lipan renderer demo"),
            logical_size: [f64::from(size.width), f64::from(size.height)],
            theme: Some(theme),
        },
        demo,
    )
}

enum Surface {
    Suspended,
    Unconfigured(SurfaceTarget),
    Configured(Box<Renderer>),
}

impl Surface {
    fn renderer(&mut self) -> Result<&mut Renderer, DemoError> {
        if let Self::Unconfigured(target) = self {
            *self = Self::Configured(Box::new(Renderer::for_window(
                target.clone(),
                AdapterChoice::System,
            )?));
        }
        match self {
            Self::Configured(renderer) => Ok(renderer),
            _ => Err(DemoError::MissingSurface),
        }
    }
}

struct NativeDemo {
    runtime: DemoRuntime,
    capture: CaptureScene,
    scale: ScaleFactor,
    frame: Option<CapturedFrame>,
    surface: Surface,
}

impl WindowApp for NativeDemo {
    type Error = DemoError;

    fn resume(
        &mut self,
        target: SurfaceTarget,
        window: &mut WindowServices<'_>,
        _: Waker,
    ) -> Result<(), DemoError> {
        let scale = ScaleFactor(window.viewport().scale);
        if self.scale != scale {
            self.capture.set_scale(scale)?;
            self.scale = scale;
        }
        self.surface = Surface::Unconfigured(target);
        Ok(())
    }

    fn suspend(&mut self) {
        self.surface = Surface::Suspended;
        self.frame = None;
        self.capture.invalidate();
    }

    fn update(&mut self, update: Update<'_>) -> Result<Schedule, DemoError> {
        let scale = ScaleFactor(update.viewport.scale);
        if self.scale != scale {
            self.capture.set_scale(scale)?;
            self.scale = scale;
        }
        let size = physical_size(update.viewport);
        self.runtime.resize(size, self.capture.metrics().cell);
        self.runtime.update(update.now, update.input)?;
        let os_close = update
            .input
            .iter()
            .any(|event| matches!(event, Input::CloseRequested));
        if os_close || self.runtime.exiting() {
            return Ok(Schedule::Exit);
        }
        let frame = self.runtime.capture();
        self.frame = self.capture.differs(&frame, size).then_some(frame);
        let deadline = self.runtime.deadline();
        Ok(if self.frame.is_some() {
            Schedule::Redraw { deadline }
        } else {
            deadline.map_or(Schedule::Wait, Schedule::UpdateAt)
        })
    }

    fn draw(
        &mut self,
        viewport: Viewport,
        _: &mut WindowServices<'_>,
        before_present: impl FnOnce(),
    ) -> Result<DrawStatus, DemoError> {
        let renderer = self.surface.renderer()?;
        if let Some(frame) = self.frame.take() {
            self.capture.update(frame, physical_size(viewport));
        } else {
            renderer.expose();
        }
        let (scene, fonts) = self.capture.rendering().ok_or(RenderError::NothingDrawn)?;
        let outcome = renderer.render(scene, fonts, before_present)?;
        self.capture.submitted();
        Ok(match outcome {
            Outcome::Skipped(Skip::Busy) => {
                DrawStatus::RetryAt(Instant::now() + Duration::from_millis(16))
            }
            _ => DrawStatus::Complete,
        })
    }
}

pub(crate) fn write_png(
    options: &Options,
    fonts: Fonts,
    output: &std::path::Path,
) -> Result<(), DemoError> {
    let cell = fonts.metrics().cell;
    let size = pixel_size(options.grid, cell);
    let runtime = DemoRuntime::new(options.appearance, options.grid, cell);
    let mut capture = CaptureScene::new(fonts, palette(options.appearance));
    capture.update(runtime.capture(), size);
    let (scene, fonts) = capture.rendering().ok_or(RenderError::NothingDrawn)?;
    let mut renderer = Renderer::offscreen(AdapterChoice::System)?;
    renderer.render(scene, fonts, || {})?;
    let png = renderer.pixels()?.to_png().map_err(io::Error::other)?;
    std::fs::write(output, png)?;
    Ok(())
}

fn physical_size(viewport: Viewport) -> PixelSize {
    let [width, height] = viewport.physical_size;
    PixelSize { width, height }
}
