//! The device and everything that lives and dies with it.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;

use tui_lipan_desktop_text::{CellMetrics, PixelSize};

use crate::{
    error::RenderError,
    glyphs::{Budget, Glyphs},
    quads::{ATTRIBUTES, IMAGE_ATTRIBUTES, IMAGE_STRIDE, STRIDE},
    recolors::Recolors,
    scene::ImageId,
    textures::{self, Textures},
};

/// What scenes are drawn into: encoded sRGB, blended in linear light. See `blend.rs`.
const TARGET_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;
/// A surface drawn on its own, linear and premultiplied. Half floats keep faint edges smooth.
const LAYER_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
const COVERAGE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R8Unorm;

/// Which GPU to draw with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AdapterChoice {
    /// The system's first choice. `WGPU_BACKEND` narrows it down.
    #[default]
    System,
    /// A CPU implementation, such as lavapipe or WARP.
    Software,
}

/// The GPU being drawn with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterInfo {
    pub name: String,
    pub driver: String,
    pub backend: String,
    pub software: bool,
}

/// What the device reported since it was last asked. Callbacks may run on any thread.
#[derive(Debug, Default)]
struct Faults {
    lost: Option<String>,
    error: Option<RenderError>,
}

type SharedFaults = Arc<Mutex<Faults>>;

fn lock(faults: &SharedFaults) -> MutexGuard<'_, Faults> {
    faults.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Creates an instance, one at a time in the whole process.
///
/// Drivers load and negotiate inside the Vulkan loader while it lists extensions, and another thread
/// doing the same then crashed in a driver that was not loaded yet (seen with NVIDIA's).
pub(crate) fn instance(descriptor: wgpu::InstanceDescriptor) -> wgpu::Instance {
    static CREATING: Mutex<()> = Mutex::new(());
    let _creating = CREATING.lock().unwrap_or_else(PoisonError::into_inner);
    wgpu::Instance::new(descriptor)
}

/// Current state of [`Warmup`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WarmupStatus {
    /// Background driver/ICD initialization is still running.
    Pending,
    /// The primary GPU instance is ready to use without blocking on driver probing.
    Ready,
    /// Background initialization failed or panicked; the app should report the error rather than
    /// waiting indefinitely for a first frame.
    Failed(String),
}

#[derive(Default)]
struct WarmupState {
    started: bool,
    outcome: Option<Result<(), String>>,
    waiters: Vec<Box<dyn FnOnce() + Send>>,
}

struct WarmupCore {
    state: Mutex<WarmupState>,
}

impl WarmupCore {
    fn new() -> Self {
        Self {
            state: Mutex::new(WarmupState::default()),
        }
    }

    fn finish(&self, outcome: Result<(), String>) {
        let waiters = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if state.outcome.is_none() {
                state.outcome = Some(outcome);
            }
            std::mem::take(&mut state.waiters)
        };
        for wake in waiters {
            wake();
        }
    }

    fn start_with(self: &Arc<Self>, init: impl FnOnce() + Send + 'static) {
        {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if state.outcome.is_some() || state.started {
                return;
            }
            state.started = true;
        }

        let core = Arc::clone(self);
        if let Err(err) = thread::Builder::new()
            .name(String::from("gpu-warmup"))
            .spawn(move || {
                struct ExitGuard(Arc<WarmupCore>);
                impl Drop for ExitGuard {
                    fn drop(&mut self) {
                        self.0.finish(Err(String::from(
                            "GPU warmup thread terminated unexpectedly",
                        )));
                    }
                }
                let guard = ExitGuard(Arc::clone(&core));
                let outcome = match catch_unwind(AssertUnwindSafe(init)) {
                    Ok(()) => Ok(()),
                    Err(payload) => Err(format!(
                        "GPU instance initialization panicked: {}",
                        panic_message(&payload)
                    )),
                };
                core.finish(outcome);
                drop(guard);
            })
        {
            self.finish(Err(format!("failed to start GPU warmup thread: {err}")));
        }
    }

    fn status(&self) -> WarmupStatus {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match &state.outcome {
            None => WarmupStatus::Pending,
            Some(Ok(())) => WarmupStatus::Ready,
            Some(Err(detail)) => WarmupStatus::Failed(detail.clone()),
        }
    }

    fn on_ready(&self, wake: impl FnOnce() + Send + 'static) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.outcome.is_some() {
            drop(state);
            wake();
            return;
        }
        state.waiters.push(Box::new(wake));
    }
}

fn panic_message(payload: &Box<dyn Any + Send>) -> String {
    if let Some(msg) = payload.downcast_ref::<&str>() {
        (*msg).to_owned()
    } else if let Some(msg) = payload.downcast_ref::<String>() {
        msg.clone()
    } else {
        String::from("unknown panic")
    }
}

static PRIMARY_INSTANCE: OnceLock<wgpu::Instance> = OnceLock::new();
static PRIMARY_WARMUP: OnceLock<Arc<WarmupCore>> = OnceLock::new();

fn primary_warmup() -> &'static Arc<WarmupCore> {
    PRIMARY_WARMUP.get_or_init(|| Arc::new(WarmupCore::new()))
}

fn primary_descriptor() -> wgpu::InstanceDescriptor {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle_from_env();
    descriptor.backends = wgpu::Backends::PRIMARY;
    descriptor
}

/// Returns the process-wide primary (`Backends::PRIMARY`) `wgpu::Instance`, creating it once.
///
/// Primary backends (Vulkan, Metal, DX12) do not require a display handle at instance creation;
/// surfaces supply their own window/display handles when created. Reusing one instance avoids
/// repeating driver/ICD scans across device-loss recovery or multiple renderers.
pub(crate) fn primary_instance() -> wgpu::Instance {
    PRIMARY_INSTANCE
        .get_or_init(|| instance(primary_descriptor()))
        .clone()
}

/// Background warmup handle for the process-wide primary GPU instance.
///
/// Lets a window host start Vulkan/Metal/DX12 instance creation before font loading and window
/// creation, while keeping the native event loop responsive until driver probing finishes.
#[derive(Clone, Copy, Debug, Default)]
pub struct Warmup {
    _private: (),
}

impl Warmup {
    /// Begins initializing the process-wide primary GPU instance on a background thread.
    ///
    /// No-op when `WGPU_BACKEND` overrides default backend selection or the primary instance is
    /// already initialized.
    pub fn start() -> Self {
        if wgpu::Backends::from_env().is_some() || PRIMARY_INSTANCE.get().is_some() {
            return Self { _private: () };
        }
        primary_warmup().start_with(|| {
            let _ = primary_instance();
        });
        Self { _private: () }
    }

    /// Current warmup status (`Pending`, `Ready`, or `Failed`).
    #[must_use]
    pub fn status(self) -> WarmupStatus {
        if wgpu::Backends::from_env().is_some() || PRIMARY_INSTANCE.get().is_some() {
            return WarmupStatus::Ready;
        }
        primary_warmup().status()
    }

    /// Runs `wake` once warmup finishes (either `Ready` or `Failed`), or immediately if already done.
    pub fn on_ready(self, wake: impl FnOnce() + Send + 'static) {
        if !matches!(self.status(), WarmupStatus::Pending) {
            wake();
            return;
        }
        primary_warmup().on_ready(wake);
    }
}

#[cfg(test)]
mod warmup_tests {
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    use super::{Warmup, WarmupCore, WarmupStatus};

    #[test]
    fn warmup_signals_on_ready_and_marks_ready() {
        let warmup = Warmup::start();
        let (tx, rx) = mpsc::channel();
        warmup.on_ready(move || {
            let _ = tx.send(());
        });
        assert!(
            rx.recv_timeout(Duration::from_secs(10)).is_ok(),
            "GPU warmup did not signal readiness"
        );
        assert_eq!(warmup.status(), WarmupStatus::Ready);
    }

    #[test]
    fn panicking_warmup_wakes_waiters_and_reports_failure() {
        let core = Arc::new(WarmupCore::new());
        let (tx, rx) = mpsc::channel();
        core.on_ready(move || {
            let _ = tx.send(());
        });
        core.start_with(|| panic!("simulated Vulkan loader crash"));

        assert!(
            rx.recv_timeout(Duration::from_secs(5)).is_ok(),
            "panicking warmup failed to wake waiting caller"
        );
        match core.status() {
            WarmupStatus::Failed(msg) => {
                assert!(msg.contains("simulated Vulkan loader crash"), "got: {msg}");
            }
            other => panic!("expected WarmupStatus::Failed, got {other:?}"),
        }

        // Waiters registered after failure are also invoked immediately.
        let (tx2, rx2) = mpsc::channel();
        core.on_ready(move || {
            let _ = tx2.send(());
        });
        assert!(rx2.try_recv().is_ok());
    }
}

pub(crate) struct Gpu {
    pub(crate) adapter: wgpu::Adapter,
    pub(crate) device: wgpu::Device,
    pub(crate) queue: wgpu::Queue,
    pub(crate) glyphs: Glyphs,
    pub(crate) textures: Textures,
    pub(crate) recolors: Recolors,
    faults: SharedFaults,
    pipelines: Pipelines,
    frame: wgpu::Buffer,
    frame_dimensions: Option<(PixelSize, u32)>,
    pub(crate) batch: Batch,
    frame_bindings: wgpu::BindGroup,
    quads: wgpu::Buffer,
    image_quads: wgpu::Buffer,
}

/// Per-window scene target and optional layer targets.
#[derive(Default)]
pub(crate) struct SurfaceBuffers {
    pub(crate) target: Option<Target>,
    layer: Option<SampledTarget>,
    coverage: Option<SampledTarget>,
}

impl SurfaceBuffers {
    /// Frees the layer targets once nothing on screen needs them.
    pub(crate) fn drop_layer(&mut self) {
        self.layer = None;
        self.coverage = None;
    }
}

/// The finished scene, kept between frames.
pub(crate) struct Target {
    pub(crate) size: PixelSize,
    pub(crate) texture: wgpu::Texture,
    pub(crate) view: wgpu::TextureView,
}

struct SampledTarget {
    view: wgpu::TextureView,
    bindings: wgpu::BindGroup,
}

struct Pipelines {
    frame_layout: wgpu::BindGroupLayout,
    /// One texture: a layer, or an image.
    texture_layout: wgpu::BindGroupLayout,
    target: wgpu::RenderPipeline,
    replace_target: wgpu::RenderPipeline,
    layer: wgpu::RenderPipeline,
    coverage: wgpu::RenderPipeline,
    composite: wgpu::RenderPipeline,
    composite_punch: wgpu::RenderPipeline,
    composite_add: wgpu::RenderPipeline,
    replace_glyph_target: wgpu::RenderPipeline,
    replace_glyph_layer: wgpu::RenderPipeline,
    glyph_coverage: wgpu::RenderPipeline,
    image_target: wgpu::RenderPipeline,
    image_layer: wgpu::RenderPipeline,
}

/// Where a pass draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Into {
    Target,
    /// A surface with its own opacity, until it is composited.
    Layer,
    /// A mask of layer backgrounds that replace the destination.
    Coverage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Draw {
    Cells,
    /// Overwrites target pixels without alpha blending (used for translucent window backgrounds).
    Replace,
    /// Layer background quads that also draw into the replacement mask.
    LayerBackground,
    /// Fill glyphs that replace the target by coverage with color in this alpha, the window
    /// background's: the glyph's color where it covers, what was there where it does not.
    ReplaceGlyph(u8),
    /// [`Draw::ReplaceGlyph`] inside a layer; also marks the replacement mask.
    ReplaceGlyphLayer(u8),
    /// Marks the replacement mask with a glyph's coverage.
    GlyphCoverage,
    Composite,
    /// Attenuates target pixels before [`Draw::CompositeAdd`] on translucent windows.
    CompositePunch,
    /// Adds a premultiplied layered surface onto a punched translucent target.
    CompositeAdd,
    /// Image quads, which are counted apart from the others.
    Image(ImageId),
}

/// Quads drawn one after another into one target.
#[derive(Debug)]
pub(crate) struct Pass {
    pub(crate) into: Into,
    /// Starts transparent instead of with what is there.
    pub(crate) clear: bool,
    pub(crate) draws: Vec<(Draw, std::ops::Range<u32>)>,
}

/// Encoded quads of one batch.
#[derive(Debug, Default)]
pub(crate) struct Batch {
    pub(crate) quads: Vec<u8>,
    pub(crate) images: Vec<u8>,
    pub(crate) passes: Vec<Pass>,
}

impl Gpu {
    pub(crate) fn new(
        instance: &wgpu::Instance,
        choice: AdapterChoice,
        surface: Option<&wgpu::Surface<'_>>,
    ) -> Result<Self, RenderError> {
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            // The loader's order knows which GPU the display hangs off; a preference does not.
            power_preference: wgpu::PowerPreference::None,
            force_fallback_adapter: choice == AdapterChoice::Software,
            compatible_surface: surface,
            apply_limit_buckets: false,
        }))
        .map_err(|error| RenderError::NoAdapter(error.to_string()))?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("tui-lipan-desktop"),
            required_limits:
                wgpu::Limits::downlevel_webgl2_defaults().using_resolution(adapter.limits()),
            ..Default::default()
        }))
        .map_err(|error| RenderError::NoDevice(error.to_string()))?;

        let faults = SharedFaults::default();
        let seen = Arc::clone(&faults);
        device.on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
            let error = match error {
                wgpu::Error::OutOfMemory { .. } => RenderError::OutOfMemory,
                error => RenderError::Internal(error.to_string()),
            };
            // The first error is the cause of the others.
            lock(&seen).error.get_or_insert(error);
        }));
        let seen = Arc::clone(&faults);
        device.set_device_lost_callback(move |reason, message| {
            lock(&seen).lost = Some(format!("{reason:?}: {message}"));
        });

        let recolors = Recolors::new(&device);
        let pipelines = Pipelines::new(&device, recolors.layout());
        let frame = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("frame"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let glyphs = Glyphs::new(&device, Budget::DEFAULT);
        let textures = Textures::new(&device, textures::Budget::DEFAULT);
        let frame_bindings = pipelines.bind_frame(&device, &frame, &glyphs);
        let quads = quad_buffer(&device, 1024 * STRIDE);
        let image_quads = quad_buffer(&device, 64 * IMAGE_STRIDE);
        let gpu = Self {
            adapter,
            device,
            queue,
            glyphs,
            textures,
            recolors,
            faults,
            pipelines,
            frame,
            frame_dimensions: None,
            batch: Batch::default(),
            frame_bindings,
            quads,
            image_quads,
        };
        gpu.check()?;
        Ok(gpu)
    }

    pub(crate) fn info(&self) -> AdapterInfo {
        let info = self.adapter.get_info();
        AdapterInfo {
            name: info.name,
            driver: format!("{} {}", info.driver, info.driver_info),
            backend: info.backend.to_string(),
            software: info.device_type == wgpu::DeviceType::Cpu,
        }
    }

    /// Reports what went wrong since the last check.
    pub(crate) fn check(&self) -> Result<(), RenderError> {
        // Runs pending callbacks. A failed poll is a lost device, which the callback reports.
        let _ = self.device.poll(wgpu::PollType::Poll);
        let mut faults = lock(&self.faults);
        if let Some(reason) = faults.lost.take() {
            return Err(RenderError::DeviceLost(reason));
        }
        faults.error.take().map_or(Ok(()), Err)
    }

    /// Makes a window's target fit the scene. Returns whether it starts over.
    pub(crate) fn resize(
        &self,
        buffers: &mut SurfaceBuffers,
        size: PixelSize,
    ) -> Result<bool, RenderError> {
        if buffers
            .target
            .as_ref()
            .is_some_and(|target| target.size == size)
        {
            return Ok(false);
        }
        let max = self.device.limits().max_texture_dimension_2d;
        if size.width > max || size.height > max {
            return Err(RenderError::TooLarge { size, max });
        }
        // Freed first, so a resize never needs room for both.
        buffers.target = None;
        buffers.drop_layer();
        let texture = self.device.create_texture(&texture_descriptor(
            "target",
            size,
            TARGET_FORMAT,
            wgpu::TextureUsages::COPY_SRC,
        ));
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        buffers.target = Some(Target {
            size,
            texture,
            view,
        });
        Ok(true)
    }

    pub(crate) fn begin_frame(&mut self, size: PixelSize, metrics: &CellMetrics) {
        if self.glyphs.fit(&self.device, metrics) {
            self.bind();
        }
        // A shared GPU can alternate windows with different cell sizes.
        let dimensions = (size, metrics.cell.width);
        if self.frame_dimensions != Some(dimensions) {
            #[expect(
                clippy::cast_precision_loss,
                reason = "texture sizes and cells are far below 2^24"
            )]
            let values = [
                size.width as f32,
                size.height as f32,
                metrics.cell.width as f32,
                0.0,
            ];
            let bytes = values.map(f32::to_ne_bytes);
            self.queue
                .write_buffer(&self.frame, 0, bytes.as_flattened());
            self.frame_dimensions = Some(dimensions);
        }
        self.glyphs.begin();
    }

    /// Uploads the images and recolor tables a scene shows and lacks.
    pub(crate) fn prepare_images(&mut self, target_id: u64, scene: &crate::scene::Scene) {
        let layout = &self.pipelines.texture_layout;
        (self.textures).prepare(&self.device, &self.queue, layout, target_id, scene);
        (self.recolors).prepare(&self.device, &self.queue, target_id, scene);
    }

    /// Releases cached image textures owned by a closed target.
    pub(crate) fn remove_target(&mut self, target_id: u64) {
        self.textures.remove_target(target_id);
    }

    /// Draws a batch. Later batches of the same frame draw over it.
    pub(crate) fn submit(&mut self, buffers: &mut SurfaceBuffers, target_id: u64, batch: &Batch) {
        if self.glyphs.upload(&self.device, &self.queue) {
            self.bind();
        }
        for (buffer, bytes) in [
            (&mut self.quads, &batch.quads),
            (&mut self.image_quads, &batch.images),
        ] {
            if bytes.is_empty() {
                continue;
            }
            let needed = bytes.len() as u64;
            if needed > buffer.size() {
                *buffer = quad_buffer(&self.device, needed.next_power_of_two());
            }
            self.queue.write_buffer(buffer, 0, bytes);
        }
        let passes = &batch.passes;
        let Some(target) = &buffers.target else {
            return;
        };
        if buffers.layer.is_none() && passes.iter().any(|pass| pass.into == Into::Layer) {
            buffers.layer = Some(self.sampled_target("layer", target.size, LAYER_FORMAT));
        }
        if buffers.coverage.is_none() && passes.iter().any(|pass| pass.into == Into::Coverage) {
            buffers.coverage =
                Some(self.sampled_target("layer coverage", target.size, COVERAGE_FORMAT));
        }
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("scene"),
            });
        for pass in passes {
            self.draw_pass(&mut encoder, buffers, target, target_id, pass);
        }
        self.queue.submit([encoder.finish()]);
    }

    fn draw_pass(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        buffers: &SurfaceBuffers,
        target: &Target,
        target_id: u64,
        pass: &Pass,
    ) {
        let (view, cells, images) = match pass.into {
            Into::Target => (
                &target.view,
                &self.pipelines.target,
                Some(&self.pipelines.image_target),
            ),
            Into::Layer => {
                let Some(layer) = &buffers.layer else { return };
                (
                    &layer.view,
                    &self.pipelines.layer,
                    Some(&self.pipelines.image_layer),
                )
            }
            Into::Coverage => {
                let Some(coverage) = &buffers.coverage else {
                    return;
                };
                (&coverage.view, &self.pipelines.coverage, None)
            }
        };
        let load = if pass.clear {
            wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)
        } else {
            wgpu::LoadOp::Load
        };
        let mut commands = begin_pass(encoder, view, load);
        commands.set_bind_group(0, &self.frame_bindings, &[]);
        for (draw, range) in &pass.draws {
            let pipeline = match draw {
                Draw::Cells | Draw::LayerBackground => cells,
                Draw::Replace => &self.pipelines.replace_target,
                Draw::ReplaceGlyph(alpha) | Draw::ReplaceGlyphLayer(alpha) => {
                    commands.set_blend_constant(wgpu::Color {
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                        a: f64::from(*alpha) / 255.0,
                    });
                    match pass.into {
                        Into::Layer => &self.pipelines.replace_glyph_layer,
                        _ => &self.pipelines.replace_glyph_target,
                    }
                }
                Draw::GlyphCoverage => &self.pipelines.glyph_coverage,
                Draw::Composite | Draw::CompositePunch | Draw::CompositeAdd => {
                    let Some(layer) = &buffers.layer else {
                        continue;
                    };
                    commands.set_bind_group(1, &layer.bindings, &[]);
                    match draw {
                        Draw::CompositePunch => {
                            let Some(coverage) = &buffers.coverage else {
                                continue;
                            };
                            commands.set_bind_group(2, &coverage.bindings, &[]);
                            &self.pipelines.composite_punch
                        }
                        Draw::CompositeAdd => &self.pipelines.composite_add,
                        _ => &self.pipelines.composite,
                    }
                }
                Draw::Image(image) => {
                    let Some((pipeline, texture)) =
                        images.zip(self.textures.get(target_id, *image))
                    else {
                        continue;
                    };
                    commands.set_pipeline(pipeline);
                    commands.set_bind_group(1, &texture.bindings, &[]);
                    commands.set_bind_group(2, &self.recolors.bindings, &[]);
                    commands.set_vertex_buffer(0, self.image_quads.slice(..));
                    commands.draw(0..4, range.clone());
                    continue;
                }
            };
            commands.set_pipeline(pipeline);
            commands.set_vertex_buffer(0, self.quads.slice(..));
            commands.draw(0..4, range.clone());
        }
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn set_glyph_budget(&mut self, budget: Budget) {
        self.glyphs = Glyphs::new(&self.device, budget);
        self.bind();
    }

    fn bind(&mut self) {
        self.frame_bindings = (self.pipelines).bind_frame(&self.device, &self.frame, &self.glyphs);
    }

    fn sampled_target(
        &self,
        label: &'static str,
        size: PixelSize,
        format: wgpu::TextureFormat,
    ) -> SampledTarget {
        let texture = self.device.create_texture(&texture_descriptor(
            label,
            size,
            format,
            wgpu::TextureUsages::empty(),
        ));
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bindings = bind_texture(&self.device, &self.pipelines.texture_layout, &view);
        SampledTarget { view, bindings }
    }
}

fn pipeline_layout(
    device: &wgpu::Device,
    label: &str,
    bindings: &[Option<&wgpu::BindGroupLayout>],
) -> wgpu::PipelineLayout {
    device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some(label),
        bind_group_layouts: bindings,
        immediate_size: 0,
    })
}

fn build_quad_pipeline(
    device: &wgpu::Device,
    module: &wgpu::ShaderModule,
    quads: &wgpu::VertexBufferLayout<'_>,
    layout: &wgpu::PipelineLayout,
    entry: &str,
    format: wgpu::TextureFormat,
    blend: wgpu::BlendState,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(entry),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some("vertex"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[Some(quads.clone())],
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleStrip,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some(entry),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: Some(blend),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

const COMPOSITE_PUNCH_BLEND: wgpu::BlendState = {
    let component = wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::Zero,
        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
        operation: wgpu::BlendOperation::Add,
    };
    wgpu::BlendState {
        color: component,
        alpha: component,
    }
};

/// `out = src + dst * (1 - coverage)`, where the shader gives the premultiplied color times
/// coverage and coverage as alpha. The alpha the glyph adds is the blend constant's, so what it
/// covers takes that alpha instead of gaining it on top of what was there.
const REPLACE_GLYPH_BLEND: wgpu::BlendState = wgpu::BlendState {
    color: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::One,
        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
        operation: wgpu::BlendOperation::Add,
    },
    alpha: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::Constant,
        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
        operation: wgpu::BlendOperation::Add,
    },
};

const MAX_BLEND: wgpu::BlendState = {
    let component = wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::One,
        dst_factor: wgpu::BlendFactor::One,
        operation: wgpu::BlendOperation::Max,
    };
    wgpu::BlendState {
        color: component,
        alpha: component,
    }
};

const COMPOSITE_ADD_BLEND: wgpu::BlendState = {
    let component = wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::One,
        dst_factor: wgpu::BlendFactor::One,
        operation: wgpu::BlendOperation::Add,
    };
    wgpu::BlendState {
        color: component,
        alpha: component,
    }
};

impl Pipelines {
    fn new(device: &wgpu::Device, recolors: &wgpu::BindGroupLayout) -> Self {
        let module = device.create_shader_module(wgpu::include_wgsl!("cells.wgsl"));
        let frame_layout = frame_layout(device);
        let texture_layout = texture_layout(device);
        let cells_layout = pipeline_layout(device, "cells", &[Some(&frame_layout)]);
        let composite_layout = pipeline_layout(
            device,
            "composite",
            &[Some(&frame_layout), Some(&texture_layout)],
        );
        let punch_layout = pipeline_layout(
            device,
            "composite punch",
            &[
                Some(&frame_layout),
                Some(&texture_layout),
                Some(&texture_layout),
            ],
        );
        let images_layout = pipeline_layout(
            device,
            "images",
            &[Some(&frame_layout), Some(&texture_layout), Some(recolors)],
        );
        let image_module = device.create_shader_module(wgpu::include_wgsl!("images.wgsl"));
        let cells = wgpu::VertexBufferLayout {
            array_stride: STRIDE,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &ATTRIBUTES,
        };
        let images = wgpu::VertexBufferLayout {
            array_stride: IMAGE_STRIDE,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &IMAGE_ATTRIBUTES,
        };
        let premul = wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING;
        let cell_pipeline = |layout, entry, format, blend| {
            build_quad_pipeline(device, &module, &cells, layout, entry, format, blend)
        };
        let image_pipeline = |format| {
            build_quad_pipeline(
                device,
                &image_module,
                &images,
                &images_layout,
                "fragment",
                format,
                premul,
            )
        };
        Self {
            target: cell_pipeline(&cells_layout, "fragment", TARGET_FORMAT, premul),
            replace_target: cell_pipeline(
                &cells_layout,
                "fragment",
                TARGET_FORMAT,
                wgpu::BlendState::REPLACE,
            ),
            layer: cell_pipeline(&cells_layout, "fragment", LAYER_FORMAT, premul),
            coverage: cell_pipeline(
                &cells_layout,
                "mark_coverage",
                COVERAGE_FORMAT,
                wgpu::BlendState::REPLACE,
            ),
            composite: cell_pipeline(&composite_layout, "composite", TARGET_FORMAT, premul),
            composite_punch: cell_pipeline(
                &punch_layout,
                "composite_punch",
                TARGET_FORMAT,
                COMPOSITE_PUNCH_BLEND,
            ),
            composite_add: cell_pipeline(
                &composite_layout,
                "composite",
                TARGET_FORMAT,
                COMPOSITE_ADD_BLEND,
            ),
            replace_glyph_target: cell_pipeline(
                &cells_layout,
                "replace_glyph",
                TARGET_FORMAT,
                REPLACE_GLYPH_BLEND,
            ),
            replace_glyph_layer: cell_pipeline(
                &cells_layout,
                "replace_glyph",
                LAYER_FORMAT,
                REPLACE_GLYPH_BLEND,
            ),
            glyph_coverage: cell_pipeline(
                &cells_layout,
                "mark_glyph_coverage",
                COVERAGE_FORMAT,
                MAX_BLEND,
            ),
            image_target: image_pipeline(TARGET_FORMAT),
            image_layer: image_pipeline(LAYER_FORMAT),
            frame_layout,
            texture_layout,
        }
    }

    fn bind_frame(
        &self,
        device: &wgpu::Device,
        frame: &wgpu::Buffer,
        glyphs: &Glyphs,
    ) -> wgpu::BindGroup {
        let [masks, colors] = glyphs.views();
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("frame"),
            layout: &self.frame_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: frame.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(masks),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(colors),
                },
            ],
        })
    }
}

/// Copies the target into a window's textures.
pub(crate) struct Presenter {
    format: wgpu::TextureFormat,
    alpha_mode: wgpu::CompositeAlphaMode,
    layout: wgpu::BindGroupLayout,
    pipeline: wgpu::RenderPipeline,
}

impl Presenter {
    pub(crate) fn new(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        alpha_mode: wgpu::CompositeAlphaMode,
    ) -> Self {
        let module = device.create_shader_module(wgpu::include_wgsl!("present.wgsl"));
        let layout = texture_layout(device);
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("present"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let encode = if format.is_srgb() { 0.0 } else { 1.0 };
        let present_alpha = match alpha_mode {
            wgpu::CompositeAlphaMode::PreMultiplied => 1.0,
            wgpu::CompositeAlphaMode::PostMultiplied => 2.0,
            _ => 0.0,
        };
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("present"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vertex"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fragment"),
                compilation_options: wgpu::PipelineCompilationOptions {
                    constants: &[("ENCODE", encode), ("ALPHA_MODE", present_alpha)],
                    ..Default::default()
                },
                targets: &[Some(format.into())],
            }),
            multiview_mask: None,
            cache: None,
        });
        Self {
            format,
            alpha_mode,
            layout,
            pipeline,
        }
    }

    pub(crate) fn format(&self) -> wgpu::TextureFormat {
        self.format
    }

    pub(crate) fn alpha_mode(&self) -> wgpu::CompositeAlphaMode {
        self.alpha_mode
    }

    pub(crate) fn copy(&self, gpu: &Gpu, target: &Target, to: &wgpu::Texture) {
        let view = to.create_view(&wgpu::TextureViewDescriptor::default());
        let bindings = bind_texture(&gpu.device, &self.layout, &target.view);
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("present"),
            });
        {
            let clear = wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT);
            let mut commands = begin_pass(&mut encoder, &view, clear);
            commands.set_pipeline(&self.pipeline);
            commands.set_bind_group(0, &bindings, &[]);
            commands.draw(0..3, 0..1);
        }
        gpu.queue.submit([encoder.finish()]);
    }
}

fn begin_pass<'a>(
    encoder: &'a mut wgpu::CommandEncoder,
    view: &wgpu::TextureView,
    load: wgpu::LoadOp<wgpu::Color>,
) -> wgpu::RenderPass<'a> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: None,
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load,
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    })
}

fn texture_descriptor(
    label: &'static str,
    size: PixelSize,
    format: wgpu::TextureFormat,
    usage: wgpu::TextureUsages,
) -> wgpu::TextureDescriptor<'static> {
    wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: size.width,
            height: size.height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: usage
            | wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    }
}

fn texture_entry(
    binding: u32,
    view_dimension: wgpu::TextureViewDimension,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: false },
            view_dimension,
            multisampled: false,
        },
        count: None,
    }
}

/// The frame's size and the glyph atlases, which every pipeline reads.
fn frame_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("frame"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            texture_entry(1, wgpu::TextureViewDimension::D2Array),
            texture_entry(2, wgpu::TextureViewDimension::D2Array),
        ],
    })
}

fn texture_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("texture"),
        entries: &[texture_entry(0, wgpu::TextureViewDimension::D2)],
    })
}

fn bind_texture(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    view: &wgpu::TextureView,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("texture"),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::TextureView(view),
        }],
    })
}

fn quad_buffer(device: &wgpu::Device, size: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("quads"),
        size,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}
