//! Draws scenes.

use std::fmt;

use tui_lipan_desktop_text::Fonts;

use crate::{
    damage::Tracker,
    error::RenderError,
    gpu::{self, AdapterChoice, AdapterInfo, Gpu},
    paint,
    pixels::{self, Pixels},
    scene::Scene,
    window::{Handle, WindowSurface},
};

/// What became of a scene.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Drawn, and handed to the display if there is a window.
    Presented,
    /// Nothing changed, so nothing was drawn.
    Unchanged,
    /// Not shown. Rendering again shows it, with or without new damage.
    Skipped(Skip),
}

/// Why a scene was not shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    /// The window has no pixels, as when minimized.
    ZeroSize,
    /// The window cannot be seen. Render again when it can.
    Occluded,
    /// The window had no texture to draw into in time. Render again soon.
    Busy,
}

/// Draws scenes into a window or offscreen, redrawing only what changed.
///
/// Lost devices and surfaces are rebuilt on the way. After an error the next call starts over and
/// draws everything.
pub struct Renderer {
    output: Output,
    choice: AdapterChoice,
    live: Option<Live>,
    tracker: Tracker,
    /// The window does not show the target yet.
    stale: bool,
}

enum Output {
    Offscreen,
    Window(Box<dyn Handle>),
}

/// Everything a lost device takes with it. Dropped in order: the surface before its instance.
struct Live {
    window: Option<WindowSurface>,
    gpu: Gpu,
    instance: wgpu::Instance,
}

impl fmt::Debug for Renderer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Renderer")
            .field("choice", &self.choice)
            .field("stale", &self.stale)
            .finish_non_exhaustive()
    }
}

impl Renderer {
    /// Draws into a window, such as an `Arc<winit::window::Window>`. Its size comes with each scene.
    pub fn for_window<W>(window: W, choice: AdapterChoice) -> Result<Self, RenderError>
    where
        W: wgpu::rwh::HasWindowHandle
            + wgpu::rwh::HasDisplayHandle
            + fmt::Debug
            + Clone
            + Send
            + Sync
            + 'static,
    {
        Self::new(Output::Window(Box::new(window)), choice)
    }

    /// Draws without a window, to be read with [`Renderer::pixels`].
    pub fn offscreen(choice: AdapterChoice) -> Result<Self, RenderError> {
        Self::new(Output::Offscreen, choice)
    }

    fn new(output: Output, choice: AdapterChoice) -> Result<Self, RenderError> {
        let live = Live::new(&output, choice)?;
        Ok(Self {
            output,
            choice,
            live: Some(live),
            tracker: Tracker::new(),
            stale: true,
        })
    }

    /// The GPU in use. `None` after an error, until the next render.
    pub fn adapter(&self) -> Option<AdapterInfo> {
        self.live.as_ref().map(|live| live.gpu.info())
    }

    /// The window lost what it showed. The next render shows it again, even without damage.
    pub fn expose(&mut self) {
        self.stale = true;
    }

    /// Draws what changed since the last scene and shows it. `before_present` runs right before a
    /// window's frame is handed to the display, and only then.
    pub fn render(
        &mut self,
        scene: &Scene,
        fonts: &mut Fonts,
        before_present: impl FnOnce(),
    ) -> Result<Outcome, RenderError> {
        if scene.size.width == 0 || scene.size.height == 0 {
            // The caller's damage is relative to this scene, which is not drawn.
            self.tracker.reset();
            return Ok(Outcome::Skipped(Skip::ZeroSize));
        }
        let mut before_present = Some(before_present);
        let mut result = self.attempt(scene, fonts, &mut before_present);
        if matches!(result, Err(RenderError::DeviceLost(_))) && before_present.is_some() {
            self.discard();
            result = self.attempt(scene, fonts, &mut before_present);
        }
        if result.is_err() {
            self.discard();
        }
        result
    }

    /// The scene last drawn. Forces nothing to be drawn.
    pub fn pixels(&self) -> Result<Pixels, RenderError> {
        let live = self.live.as_ref().ok_or(RenderError::NothingDrawn)?;
        pixels::read(&live.gpu)
    }

    fn discard(&mut self) {
        self.live = None;
        self.tracker.reset();
        self.stale = true;
    }

    fn attempt(
        &mut self,
        scene: &Scene,
        fonts: &mut Fonts,
        before_present: &mut Option<impl FnOnce()>,
    ) -> Result<Outcome, RenderError> {
        let live = match &mut self.live {
            Some(live) => live,
            None => self.live.insert(Live::new(&self.output, self.choice)?),
        };
        let gpu = &mut live.gpu;
        gpu.check()?;
        if gpu.resize(scene.size)? {
            self.tracker.reset();
        }
        gpu.begin_frame(scene.size, &scene.metrics);
        gpu.prepare_images(scene);
        let glyphs = &mut gpu.glyphs;
        let region = self
            .tracker
            .advance(scene, &mut |glyph| glyphs.extent(fonts, glyph.placed.key));
        if !region.is_empty() {
            paint::paint(gpu, fonts, scene, self.tracker.surfaces(), &region);
            self.stale = true;
        }
        gpu.check()?;
        if !self.stale {
            return Ok(Outcome::Unchanged);
        }
        let transparent = scene.background.0[3] < u8::MAX;
        let outcome = match (&mut live.window, &self.output, &gpu.target) {
            (Some(window), Output::Window(handle), Some(target)) => {
                let handle = handle.as_ref();
                window.present(&live.instance, handle, gpu, target, transparent, || {
                    if let Some(run) = before_present.take() {
                        run();
                    }
                })?
            }
            _ => Outcome::Presented,
        };
        self.stale = outcome != Outcome::Presented;
        Ok(outcome)
    }
}

impl Live {
    fn new(output: &Output, choice: AdapterChoice) -> Result<Self, RenderError> {
        if wgpu::Backends::from_env().is_some() {
            return Self::with_backends(output, choice, None);
        }
        // Try primary backends (Vulkan / Metal / DX12) first so startup does not pay for
        // EGL/OpenGL probing when a primary adapter is available, falling back to GL if needed.
        match Self::with_backends(output, choice, Some(wgpu::Backends::PRIMARY)) {
            Ok(live) => Ok(live),
            Err(primary_err) => Self::with_backends(output, choice, Some(wgpu::Backends::GL))
                .map_err(|_| primary_err),
        }
    }

    fn with_backends(
        output: &Output,
        choice: AdapterChoice,
        backends: Option<wgpu::Backends>,
    ) -> Result<Self, RenderError> {
        let instance = if backends == Some(wgpu::Backends::PRIMARY) {
            gpu::primary_instance()
        } else {
            let mut descriptor = match output {
                Output::Offscreen => {
                    wgpu::InstanceDescriptor::new_without_display_handle_from_env()
                }
                Output::Window(handle) => {
                    wgpu::InstanceDescriptor::new_with_display_handle_from_env(handle.display())
                }
            };
            if let Some(backends) = backends {
                descriptor.backends = backends;
            }
            gpu::instance(descriptor)
        };
        let window = match output {
            Output::Offscreen => None,
            Output::Window(handle) => Some(WindowSurface::new(&instance, handle.as_ref())?),
        };
        let surface = window.as_ref().map(WindowSurface::surface);
        let gpu = Gpu::new(&instance, choice, surface)?;
        Ok(Self {
            window,
            gpu,
            instance,
        })
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "../tests/support/mod.rs"]
mod support;

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use tui_lipan_desktop_text::FaceStyle;

    use super::support::{Line, add, add_image, draw, fonts, picture, rect, renderer, rgb, scene};
    use crate::{
        glyphs::{Budget, Glyphs},
        scene::{Damage, ImageId, ImagePlacement, ImagePlane},
        textures::{self, Textures},
    };

    #[test]
    fn a_lost_device_is_rebuilt_and_everything_drawn_again() {
        let mut fonts = fonts(1.0);
        let mut scene = scene(&fonts, 6, 1, rgb(0x0018_1825));
        let line = Line::default().regular(&mut fonts, 0, "again", rgb(0x00cd_d6f4));
        add(&mut scene, 1, (0.0, 0.0), 6, vec![line]);
        let mut renderer = renderer();
        let before = draw(&mut renderer, &mut fonts, &scene);
        renderer.live.as_ref().expect("live").gpu.device.destroy();
        scene.surfaces[0].damage = Damage::None;
        assert!(draw(&mut renderer, &mut fonts, &scene) == before);
    }

    /// A frame with more glyphs than the atlas holds is drawn in batches, also in the middle of a
    /// faded surface.
    #[test]
    fn more_glyphs_than_the_atlas_holds() {
        let mut fonts = fonts(1.0);
        let mut scene = scene(&fonts, 32, 7, rgb(0x0018_1825));
        let letters: Vec<char> = ('!'..='~').collect();
        for (id, opacity) in [(1_u8, 1.0), (2, 0.5)] {
            let mut lines = Vec::new();
            for style in [FaceStyle::Regular, FaceStyle::Bold] {
                for text in letters.chunks(32) {
                    let text: String = text.iter().collect();
                    let color = rgb(0x00cd_d6f4);
                    lines.push(Line::default().text(&mut fonts, 0, 1, style, &text, color));
                }
            }
            add(&mut scene, id.into(), (4.0 * f32::from(id), 5.0), 32, lines);
            if let Some(surface) = scene.surfaces.last_mut() {
                surface.opacity = opacity;
            }
        }
        let mut roomy = renderer();
        let expected = draw(&mut roomy, &mut fonts, &scene);

        let mut tight = renderer();
        let gpu = &mut tight.live.as_mut().expect("live").gpu;
        let budget = Budget {
            min_page: 64,
            mask_pages: 1,
            color_pages: 1,
        };
        gpu.glyphs = Glyphs::new(&gpu.device, budget);
        assert!(draw(&mut tight, &mut fonts, &scene) == expected);
    }

    /// Textures no surface shows go, least recently shown first, once they take more than the
    /// budget; those shown stay whatever they take. An image over the limit is scaled down.
    #[test]
    fn hidden_images_go_past_the_budget() {
        let mut fonts = fonts(1.0);
        let mut scene = scene(&fonts, 10, 4, rgb(0x0018_1825));
        add(&mut scene, 1, (0.0, 0.0), 10, Vec::new());
        for id in 1..=3 {
            add_image(&mut scene, id, 0, picture(32, 32, |_, _| [9, 9, 9, 255]));
        }
        add_image(&mut scene, 4, 0, picture(128, 128, |_, _| [9, 9, 9, 255]));
        let mut renderer = renderer();
        let gpu = &mut renderer.live.as_mut().expect("live").gpu;
        let small = 32 * 32 * 4;
        let budget = textures::Budget {
            kept: 2 * small,
            image: 64 * 64 * 4,
        };
        gpu.textures = Textures::new(&gpu.device, budget);
        let mut show = |ids: &[u64]| {
            scene.surfaces[0].images = (ids.iter())
                .map(|id| ImagePlacement {
                    image: ImageId(*id),
                    source: rect(0, 0, 32, 32),
                    dest: rect(0, 0, 32, 32),
                    visible: vec![rect(0, 0, 32, 32)],
                    plane: ImagePlane::AboveText,
                    recolored: Vec::new(),
                })
                .collect();
            draw(&mut renderer, &mut fonts, &scene);
            let textures = &renderer.live.as_ref().expect("live").gpu.textures;
            let kept: Vec<u64> = (1..=4)
                .filter(|id| textures.get(ImageId(*id)).is_some())
                .collect();
            (kept, textures.bytes())
        };
        assert_eq!(show(&[1, 2, 3]), (vec![1, 2, 3], 3 * small));
        assert_eq!(show(&[3]), (vec![2, 3], 2 * small));
        assert_eq!(show(&[2]), (vec![2, 3], 2 * small));
        assert_eq!(show(&[1]), (vec![1, 2], 2 * small));
        assert_eq!(show(&[4]), (vec![4], 64 * 64 * 4));
    }
}
