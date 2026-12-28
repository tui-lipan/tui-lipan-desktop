//! Draws scenes.

use std::fmt;

use tui_lipan_desktop_text::Fonts;

use crate::{
    damage::Tracker,
    error::RenderError,
    gpu::{self, AdapterChoice, AdapterInfo, Gpu, SurfaceBuffers},
    paint,
    pixels::{self, Pixels},
    scene::Scene,
    window::{Handle, PresentTiming, WindowSurface},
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

/// Shared GPU device, pipelines, glyph atlas and image cache across one or more [`WindowTarget`]s.
///
/// Lost devices are rebuilt on demand. Each [`WindowTarget`] notices the new device generation and
/// rebuilds its swapchain surface and offscreen target on its next render.
pub struct GpuContext {
    choice: AdapterChoice,
    live: Option<SharedGpu>,
    generation: u64,
    next_target_id: u64,
}

/// Per-window (or offscreen) render target sharing a [`GpuContext`].
pub struct WindowTarget {
    id: u64,
    output: Output,
    window: Option<WindowSurface>,
    buffers: SurfaceBuffers,
    tracker: Tracker,
    /// The window does not show the target yet.
    stale: bool,
    /// Matches [`GpuContext::generation`] while `window` and `buffers` belong to the current device.
    generation: u64,
}

/// Draws scenes into a single window or offscreen, redrawing only what changed.
///
/// Lost devices and surfaces are rebuilt on the way. After an error the next call starts over and
/// draws everything. For multiple windows sharing one device and glyph atlas, use [`GpuContext`]
/// and [`WindowTarget`].
pub struct Renderer {
    // Dropped before `gpu` so the window surface and target textures release before the device.
    target: WindowTarget,
    gpu: GpuContext,
}

enum Output {
    Offscreen,
    Window(Box<dyn Handle>),
}

/// Shared device state that a lost device takes with it.
struct SharedGpu {
    gpu: Gpu,
    instance: wgpu::Instance,
}

impl fmt::Debug for GpuContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GpuContext")
            .field("choice", &self.choice)
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for WindowTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WindowTarget")
            .field("id", &self.id)
            .field("stale", &self.stale)
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for Renderer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Renderer")
            .field("choice", &self.gpu.choice)
            .field("stale", &self.target.stale)
            .finish_non_exhaustive()
    }
}

impl GpuContext {
    /// Creates a shared GPU context compatible with `window` and its first [`WindowTarget`].
    pub fn for_window<W>(
        window: W,
        choice: AdapterChoice,
    ) -> Result<(Self, WindowTarget), RenderError>
    where
        W: wgpu::rwh::HasWindowHandle
            + wgpu::rwh::HasDisplayHandle
            + fmt::Debug
            + Clone
            + Send
            + Sync
            + 'static,
    {
        let output = Output::Window(Box::new(window));
        let (live, surface) = SharedGpu::new(&output, choice)?;
        let context = Self {
            choice,
            live: Some(live),
            generation: 1,
            next_target_id: 2,
        };
        let target = WindowTarget {
            id: 1,
            output,
            window: surface,
            buffers: SurfaceBuffers::default(),
            tracker: Tracker::new(),
            stale: true,
            generation: context.generation,
        };
        Ok((context, target))
    }

    /// Creates a shared offscreen GPU context.
    pub fn offscreen(choice: AdapterChoice) -> Result<Self, RenderError> {
        let (live, _) = SharedGpu::new(&Output::Offscreen, choice)?;
        Ok(Self {
            choice,
            live: Some(live),
            generation: 1,
            next_target_id: 1,
        })
    }

    /// Creates another window target backed by this GPU context.
    pub fn create_window_target<W>(&mut self, window: W) -> Result<WindowTarget, RenderError>
    where
        W: wgpu::rwh::HasWindowHandle
            + wgpu::rwh::HasDisplayHandle
            + fmt::Debug
            + Clone
            + Send
            + Sync
            + 'static,
    {
        let output = Output::Window(Box::new(window));
        let surface = if let Some(live) = &self.live {
            match &output {
                Output::Window(handle) => {
                    Some(WindowSurface::new(&live.instance, handle.as_ref())?)
                }
                Output::Offscreen => None,
            }
        } else {
            let (live, surface) = SharedGpu::new(&output, self.choice)?;
            self.live = Some(live);
            self.generation = self.generation.saturating_add(1);
            surface
        };
        let id = self.alloc_target_id();
        Ok(WindowTarget {
            id,
            output,
            window: surface,
            buffers: SurfaceBuffers::default(),
            tracker: Tracker::new(),
            stale: true,
            generation: self.generation,
        })
    }

    /// Creates another offscreen target backed by this GPU context.
    #[must_use]
    pub fn create_offscreen_target(&mut self) -> WindowTarget {
        let id = self.alloc_target_id();
        WindowTarget {
            id,
            output: Output::Offscreen,
            window: None,
            buffers: SurfaceBuffers::default(),
            tracker: Tracker::new(),
            stale: true,
            generation: self.generation,
        }
    }

    /// Drops `target` and frees its cached image textures from the shared GPU cache.
    pub fn release_target(&mut self, target: WindowTarget) {
        let id = target.id;
        drop(target);
        if let Some(live) = &mut self.live {
            live.gpu.remove_target(id);
        }
    }

    /// The GPU in use. `None` after an error, until the next render.
    pub fn adapter(&self) -> Option<AdapterInfo> {
        self.live.as_ref().map(|live| live.gpu.info())
    }

    fn alloc_target_id(&mut self) -> u64 {
        let id = self.next_target_id;
        self.next_target_id = self.next_target_id.saturating_add(1);
        id
    }

    fn discard(&mut self) {
        self.live = None;
        self.generation = self.generation.saturating_add(1);
    }

    fn ensure_live(
        &mut self,
        output: &Output,
    ) -> Result<(&mut SharedGpu, Option<WindowSurface>, u64), RenderError> {
        let mut created_surface = None;
        if self.live.is_none() {
            let (live, surface) = SharedGpu::new(output, self.choice)?;
            self.live = Some(live);
            self.generation = self.generation.saturating_add(1);
            created_surface = surface;
        }
        let generation = self.generation;
        self.live
            .as_mut()
            .map(|live| (live, created_surface, generation))
            .ok_or(RenderError::NothingDrawn)
    }
}

impl WindowTarget {
    /// The window lost what it showed. The next render shows it again, even without damage.
    pub fn expose(&mut self) {
        self.stale = true;
    }

    /// Draws what changed since the last scene and shows it. `before_present` runs right before a
    /// window's frame is handed to the display, and only then.
    pub fn render(
        &mut self,
        gpu: &mut GpuContext,
        scene: &Scene,
        fonts: &mut Fonts,
        before_present: impl FnOnce(),
    ) -> Result<Outcome, RenderError> {
        if scene.size.width == 0 || scene.size.height == 0 {
            // The caller's damage is relative to this scene, which is not drawn.
            self.tracker.reset();
            return Ok(Outcome::Skipped(Skip::ZeroSize));
        }
        if self.generation != gpu.generation {
            self.reset_for_device();
        }
        let mut before_present = Some(before_present);
        let mut result = self.attempt(gpu, scene, fonts, &mut before_present);
        if matches!(result, Err(RenderError::DeviceLost(_))) && before_present.is_some() {
            self.reset_for_device();
            gpu.discard();
            result = self.attempt(gpu, scene, fonts, &mut before_present);
        }
        if result.is_err() {
            self.reset_for_device();
            gpu.discard();
        }
        result
    }

    /// When the last frame shown in a window passed each step. `None` before one was.
    pub fn present_timing(&self) -> Option<PresentTiming> {
        self.window.as_ref().and_then(WindowSurface::timing)
    }

    /// The scene last drawn into this target. Forces nothing to be drawn.
    pub fn pixels(&self, gpu: &GpuContext) -> Result<Pixels, RenderError> {
        let live = gpu.live.as_ref().ok_or(RenderError::NothingDrawn)?;
        if self.generation != gpu.generation {
            return Err(RenderError::NothingDrawn);
        }
        pixels::read(&live.gpu, self.buffers.target.as_ref())
    }

    fn reset_for_device(&mut self) {
        self.window = None;
        self.buffers = SurfaceBuffers::default();
        self.tracker.reset();
        self.stale = true;
        self.generation = 0;
    }

    fn attempt(
        &mut self,
        context: &mut GpuContext,
        scene: &Scene,
        fonts: &mut Fonts,
        before_present: &mut Option<impl FnOnce()>,
    ) -> Result<Outcome, RenderError> {
        let (live, created_surface, generation) = context.ensure_live(&self.output)?;
        if self.generation != generation {
            self.window = created_surface;
            self.buffers = SurfaceBuffers::default();
            self.tracker.reset();
            self.stale = true;
            self.generation = generation;
        }
        if self.window.is_none()
            && let Output::Window(handle) = &self.output
        {
            self.window = Some(WindowSurface::new(&live.instance, handle.as_ref())?);
        }
        let gpu = &mut live.gpu;
        gpu.check()?;
        if gpu.resize(&mut self.buffers, scene.size)? {
            self.tracker.reset();
        }
        gpu.begin_frame(scene.size, &scene.metrics);
        gpu.prepare_images(self.id, scene);
        let glyphs = &mut gpu.glyphs;
        let region = self.tracker.advance(scene, &mut |glyph| {
            glyphs
                .measure(fonts, glyph.placed.key)
                .map(|measured| measured.extent)
        });
        if !region.is_empty() {
            paint::paint(
                gpu,
                &mut self.buffers,
                self.id,
                fonts,
                scene,
                self.tracker.surfaces(),
                &region,
            );
            self.stale = true;
        }
        gpu.check()?;
        if !self.stale {
            return Ok(Outcome::Unchanged);
        }
        let transparent = scene.background.0[3] < u8::MAX;
        let outcome = match (&mut self.window, &self.output, &self.buffers.target) {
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
        let (gpu, target) = GpuContext::for_window(window, choice)?;
        Ok(Self { target, gpu })
    }

    /// Draws without a window, to be read with [`Renderer::pixels`].
    pub fn offscreen(choice: AdapterChoice) -> Result<Self, RenderError> {
        let mut gpu = GpuContext::offscreen(choice)?;
        let target = gpu.create_offscreen_target();
        Ok(Self { target, gpu })
    }

    /// The GPU in use. `None` after an error, until the next render.
    pub fn adapter(&self) -> Option<AdapterInfo> {
        self.gpu.adapter()
    }

    /// The window lost what it showed. The next render shows it again, even without damage.
    pub fn expose(&mut self) {
        self.target.expose();
    }

    /// Draws what changed since the last scene and shows it. `before_present` runs right before a
    /// window's frame is handed to the display, and only then.
    pub fn render(
        &mut self,
        scene: &Scene,
        fonts: &mut Fonts,
        before_present: impl FnOnce(),
    ) -> Result<Outcome, RenderError> {
        self.target
            .render(&mut self.gpu, scene, fonts, before_present)
    }

    /// The scene last drawn. Forces nothing to be drawn.
    pub fn pixels(&self) -> Result<Pixels, RenderError> {
        self.target.pixels(&self.gpu)
    }
}

impl SharedGpu {
    fn new(
        output: &Output,
        choice: AdapterChoice,
    ) -> Result<(Self, Option<WindowSurface>), RenderError> {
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
    ) -> Result<(Self, Option<WindowSurface>), RenderError> {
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
        Ok((Self { gpu, instance }, window))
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
        AdapterChoice, GpuContext, Outcome,
        glyphs::Budget,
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
        renderer
            .gpu
            .live
            .as_ref()
            .expect("live")
            .gpu
            .device
            .destroy();
        scene.surfaces[0].damage = Damage::None;
        assert!(draw(&mut renderer, &mut fonts, &scene) == before);
    }

    /// A frame with more glyphs than the atlas holds is drawn in batches, also in the middle of a
    /// faded surface.
    #[test]
    fn more_glyphs_than_the_atlas_holds() {
        let mut fonts = fonts(1.0);
        let background = crate::Rgba([24, 24, 37, 120]);
        let mut scene = scene(&fonts, 32, 7, background);
        let letters: Vec<char> = ('!'..='~').collect();
        for (id, opacity) in [(1_u8, 1.0), (2, 0.5)] {
            let mut lines = Vec::new();
            for style in [FaceStyle::Regular, FaceStyle::Bold] {
                for text in letters.chunks(32) {
                    let text: String = text.iter().collect();
                    let color = rgb(0x00cd_d6f4);
                    // A translucent background in the first batch must still replace
                    // what is underneath it after later glyphs fill the atlas.
                    lines.push(
                        Line::default()
                            .background(0..16, background)
                            .text(&mut fonts, 0, 1, style, &text, color),
                    );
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
        let gpu = &mut tight.gpu.live.as_mut().expect("live").gpu;
        let budget = Budget {
            min_page: 64,
            mask_pages: 1,
            color_pages: 1,
        };
        gpu.set_glyph_budget(budget);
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
        let gpu = &mut renderer.gpu.live.as_mut().expect("live").gpu;
        let small = 32 * 32 * 4;
        let budget = textures::Budget {
            kept: 2 * small,
            image: 64 * 64 * 4,
        };
        gpu.textures = Textures::new(&gpu.device, budget);
        let target_id = renderer.target.id;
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
            let textures = &renderer.gpu.live.as_ref().expect("live").gpu.textures;
            let kept: Vec<u64> = (1..=4)
                .filter(|id| textures.get(target_id, ImageId(*id)).is_some())
                .collect();
            (kept, textures.bytes())
        };
        assert_eq!(show(&[1, 2, 3]), (vec![1, 2, 3], 3 * small));
        assert_eq!(show(&[3]), (vec![2, 3], 2 * small));
        assert_eq!(show(&[2]), (vec![2, 3], 2 * small));
        assert_eq!(show(&[1]), (vec![1, 2], 2 * small));
        assert_eq!(show(&[4]), (vec![4], 64 * 64 * 4));
    }

    #[test]
    fn multiple_targets_share_gpu_context_and_isolate_image_ids() {
        let mut fonts = fonts(1.0);
        let mut scene_a = scene(&fonts, 8, 2, rgb(0x0018_1825));
        let line_a = Line::default().regular(&mut fonts, 0, "alpha", rgb(0x00cd_d6f4));
        add(&mut scene_a, 1, (0.0, 0.0), 8, vec![line_a]);
        add_image(
            &mut scene_a,
            7,
            0,
            picture(16, 16, |_, _| [220, 40, 40, 255]),
        );
        scene_a.surfaces[0].images.push(ImagePlacement {
            image: ImageId(7),
            source: rect(0, 0, 16, 16),
            dest: rect(0, 0, 16, 16),
            visible: vec![rect(0, 0, 16, 16)],
            plane: ImagePlane::AboveText,
            recolored: Vec::new(),
        });

        let mut scene_b = scene(&fonts, 8, 2, rgb(0x0010_2030));
        let line_b = Line::default().regular(&mut fonts, 0, "alpha", rgb(0x00a6_e3a1));
        add(&mut scene_b, 1, (0.0, 0.0), 8, vec![line_b]);
        // Same ImageId(7), different pixels: target namespaces must stay isolated.
        add_image(
            &mut scene_b,
            7,
            0,
            picture(16, 16, |_, _| [40, 220, 80, 255]),
        );
        scene_b.surfaces[0].images.push(ImagePlacement {
            image: ImageId(7),
            source: rect(0, 0, 16, 16),
            dest: rect(0, 0, 16, 16),
            visible: vec![rect(0, 0, 16, 16)],
            plane: ImagePlane::AboveText,
            recolored: Vec::new(),
        });

        let mut gpu = GpuContext::offscreen(AdapterChoice::Software)
            .or_else(|_| GpuContext::offscreen(AdapterChoice::System))
            .expect("tests need some GPU");
        let mut target_a = gpu.create_offscreen_target();
        let mut target_b = gpu.create_offscreen_target();

        assert_eq!(
            target_a
                .render(&mut gpu, &scene_a, &mut fonts, || {})
                .expect("render A"),
            Outcome::Presented
        );
        assert_eq!(
            target_b
                .render(&mut gpu, &scene_b, &mut fonts, || {})
                .expect("render B"),
            Outcome::Presented
        );

        let pixels_a = target_a.pixels(&gpu).expect("pixels A");
        let pixels_b = target_b.pixels(&gpu).expect("pixels B");
        assert_eq!(&pixels_a.rgba[0..4], &[220, 40, 40, 255]);
        assert_eq!(&pixels_b.rgba[0..4], &[40, 220, 80, 255]);

        // Unchanged frame on target A stays Unchanged even after target B rendered.
        scene_a.surfaces[0].damage = Damage::None;
        assert_eq!(
            target_a
                .render(&mut gpu, &scene_a, &mut fonts, || {})
                .expect("unchanged A"),
            Outcome::Unchanged
        );

        // Device loss recovers both targets seamlessly.
        gpu.live.as_ref().expect("live").gpu.device.destroy();
        scene_b.surfaces[0].damage = Damage::None;
        assert_eq!(
            target_a
                .render(&mut gpu, &scene_a, &mut fonts, || {})
                .expect("recover A"),
            Outcome::Presented
        );
        assert_eq!(
            target_b
                .render(&mut gpu, &scene_b, &mut fonts, || {})
                .expect("recover B"),
            Outcome::Presented
        );
        assert_eq!(target_a.pixels(&gpu).expect("recovered A"), pixels_a);
        assert_eq!(target_b.pixels(&gpu).expect("recovered B"), pixels_b);

        // Releasing target B frees its image textures without disturbing target A.
        let bytes_before = gpu.live.as_ref().expect("live").gpu.textures.bytes();
        gpu.release_target(target_b);
        let bytes_after = gpu.live.as_ref().expect("live").gpu.textures.bytes();
        assert!(bytes_after < bytes_before);
        assert_eq!(target_a.pixels(&gpu).expect("A intact"), pixels_a);
    }
}
