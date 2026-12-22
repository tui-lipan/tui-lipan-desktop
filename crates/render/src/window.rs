//! A window's surface, and getting the finished target onto it.

use std::{fmt, time::Instant};

use tui_lipan_desktop_text::PixelSize;

use crate::{
    error::RenderError,
    gpu::{Gpu, Presenter, Target},
    renderer::{Outcome, Skip},
};

/// Attempts to get a texture before leaving it to the next frame.
const ATTEMPTS: usize = 3;

/// A window handle that can make its surface again.
pub(crate) trait Handle: Send + Sync {
    fn target(&self) -> wgpu::SurfaceTarget<'static>;
    fn display(&self) -> Box<dyn wgpu::wgt::WgpuHasDisplayHandle>;
}

impl<W> Handle for W
where
    W: wgpu::rwh::HasWindowHandle
        + wgpu::rwh::HasDisplayHandle
        + fmt::Debug
        + Clone
        + Send
        + Sync
        + 'static,
{
    fn target(&self) -> wgpu::SurfaceTarget<'static> {
        self.clone().into()
    }

    fn display(&self) -> Box<dyn wgpu::wgt::WgpuHasDisplayHandle> {
        Box::new(self.clone())
    }
}

/// When a frame passed each step on its way out. Submitting commands does not wait for the GPU to
/// run them, so none of these says when the frame was finished or visible.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PresentTiming {
    /// The scene's commands were submitted.
    pub drawn: Instant,
    /// The display system handed over a texture.
    pub acquired: Instant,
    /// The copy into that texture was submitted.
    pub submitted: Instant,
    /// The texture was queued for display.
    pub queued: Instant,
}

/// Whether the window's textures match what the display system wants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fit {
    Unknown,
    Good,
    /// Works, but reconfiguring did not make it better.
    Tolerated,
}

pub(crate) struct WindowSurface {
    surface: wgpu::Surface<'static>,
    presenter: Option<Presenter>,
    configured: Option<(PixelSize, bool)>,
    fit: Fit,
    timing: Option<PresentTiming>,
}

impl WindowSurface {
    pub(crate) fn new(instance: &wgpu::Instance, handle: &dyn Handle) -> Result<Self, RenderError> {
        let surface = instance
            .create_surface(handle.target())
            .map_err(|error| RenderError::Surface(error.to_string()))?;
        Ok(Self {
            surface,
            presenter: None,
            configured: None,
            fit: Fit::Unknown,
            timing: None,
        })
    }

    pub(crate) fn surface(&self) -> &wgpu::Surface<'static> {
        &self.surface
    }

    pub(crate) fn timing(&self) -> Option<PresentTiming> {
        self.timing
    }

    fn configure(
        &mut self,
        gpu: &Gpu,
        size: PixelSize,
        transparent: bool,
    ) -> Result<(), RenderError> {
        let caps = self.surface.get_capabilities(&gpu.adapter);
        // A format that takes our bytes as they are; otherwise one that encodes them back.
        let format = (caps.formats.iter())
            .find(|format| {
                matches!(
                    format,
                    wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm
                )
            })
            .or_else(|| caps.formats.iter().find(|format| format.is_srgb()))
            .copied()
            .ok_or_else(|| RenderError::Surface("no 8-bit format".to_owned()))?;
        let pick = |wanted: wgpu::CompositeAlphaMode| caps.alpha_modes.contains(&wanted);
        let alpha_mode = if transparent {
            if pick(wgpu::CompositeAlphaMode::PreMultiplied) {
                wgpu::CompositeAlphaMode::PreMultiplied
            } else if pick(wgpu::CompositeAlphaMode::PostMultiplied) {
                wgpu::CompositeAlphaMode::PostMultiplied
            } else if pick(wgpu::CompositeAlphaMode::Inherit) {
                wgpu::CompositeAlphaMode::Inherit
            } else {
                wgpu::CompositeAlphaMode::Auto
            }
        } else if pick(wgpu::CompositeAlphaMode::Opaque) {
            wgpu::CompositeAlphaMode::Opaque
        } else {
            wgpu::CompositeAlphaMode::Auto
        };
        // Mailbox shows the newest frame and never blocks the event loop behind an unseen window.
        let present_mode = if caps.present_modes.contains(&wgpu::PresentMode::Mailbox) {
            wgpu::PresentMode::Mailbox
        } else {
            wgpu::PresentMode::Fifo
        };
        self.surface.configure(
            &gpu.device,
            &wgpu::SurfaceConfiguration {
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                format,
                color_space: wgpu::SurfaceColorSpace::Auto,
                width: size.width,
                height: size.height,
                desired_maximum_frame_latency: 1,
                present_mode,
                alpha_mode,
                view_formats: Vec::new(),
            },
        );
        gpu.check()?;
        let presenter_matches = self
            .presenter
            .as_ref()
            .is_some_and(|p| p.format() == format && p.alpha_mode() == alpha_mode);
        if !presenter_matches {
            self.presenter = Some(Presenter::new(&gpu.device, format, alpha_mode));
        }
        self.configured = Some((size, transparent));
        Ok(())
    }

    pub(crate) fn present(
        &mut self,
        instance: &wgpu::Instance,
        handle: &dyn Handle,
        gpu: &Gpu,
        target: &Target,
        transparent: bool,
        before_present: impl FnOnce(),
    ) -> Result<Outcome, RenderError> {
        let drawn = Instant::now();
        for _ in 0..ATTEMPTS {
            if self.configured != Some((target.size, transparent)) {
                self.configure(gpu, target.size, transparent)?;
            }
            let (texture, suboptimal) = match self.surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(texture) => (texture, false),
                wgpu::CurrentSurfaceTexture::Suboptimal(texture) => (texture, true),
                wgpu::CurrentSurfaceTexture::Timeout => return Ok(Outcome::Skipped(Skip::Busy)),
                wgpu::CurrentSurfaceTexture::Occluded => {
                    return Ok(Outcome::Skipped(Skip::Occluded));
                }
                wgpu::CurrentSurfaceTexture::Outdated => {
                    self.configured = None;
                    continue;
                }
                wgpu::CurrentSurfaceTexture::Lost => {
                    gpu.check()?;
                    self.recreate(instance, handle)?;
                    continue;
                }
                wgpu::CurrentSurfaceTexture::Validation => {
                    gpu.check()?;
                    self.configured = None;
                    continue;
                }
            };
            let acquired = Instant::now();
            if let Some(presenter) = &self.presenter {
                presenter.copy(gpu, target, &texture.texture);
            }
            gpu.check()?;
            let submitted = Instant::now();
            before_present();
            gpu.queue.present(texture);
            self.timing = Some(PresentTiming {
                drawn,
                acquired,
                submitted,
                queued: Instant::now(),
            });
            match (suboptimal, self.fit) {
                (false, _) => self.fit = Fit::Good,
                (true, Fit::Good) => {
                    self.fit = Fit::Tolerated;
                    self.configured = None;
                }
                (true, Fit::Unknown) => self.fit = Fit::Tolerated,
                (true, Fit::Tolerated) => {}
            }
            return Ok(Outcome::Presented);
        }
        Ok(Outcome::Skipped(Skip::Busy))
    }

    fn recreate(
        &mut self,
        instance: &wgpu::Instance,
        handle: &dyn Handle,
    ) -> Result<(), RenderError> {
        let surface = instance
            .create_surface(handle.target())
            .map_err(|error| RenderError::Surface(error.to_string()))?;
        self.surface = surface;
        self.configured = None;
        self.fit = Fit::Unknown;
        Ok(())
    }
}
