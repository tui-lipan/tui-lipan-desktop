//! Image textures: uploaded once per revision, kept within a budget while nothing shows them.

use std::collections::HashMap;

use tui_lipan_desktop_text::{PixelRect, PixelSize};

use crate::scene::{ImageId, ImagePixels, Scene};

/// Linear light, as everything is blended in. Sampling decodes it.
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;

/// How much texture memory images may take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Budget {
    /// Images that no surface shows are dropped, least recently shown first, past this many bytes.
    /// Those shown are always kept.
    pub(crate) kept: u64,
    /// An image larger than this is drawn from a copy scaled down to fit.
    pub(crate) image: u64,
}

impl Budget {
    /// Ghostty's default image storage limit, and a 4096 by 4096 image.
    pub(crate) const DEFAULT: Self = Self {
        kept: 320 << 20,
        image: 64 << 20,
    };
}

/// Identifies an image texture scoped to a specific render target so independent windows never
/// collide on per-scene [`ImageId`]s.
pub(crate) type TextureKey = (u64, ImageId);

/// The textures of a device.
pub(crate) struct Textures {
    budget: Budget,
    entries: HashMap<TextureKey, ImageTexture>,
    bytes: u64,
    /// Counts scenes, to tell which texture was shown last.
    frame: u64,
    mipmaps: Mipmaps,
}

/// One image's texture.
pub(crate) struct ImageTexture {
    revision: u64,
    texture: wgpu::Texture,
    pub(crate) bindings: wgpu::BindGroup,
    /// Texels per image pixel, below one when the image was scaled down to fit the budget.
    pub(crate) scale: [f32; 2],
    bytes: u64,
    shown: u64,
}

impl ImageTexture {
    /// `source`, an area of the image, in texels.
    pub(crate) fn texels(&self, source: PixelRect) -> [f32; 4] {
        #[expect(clippy::cast_precision_loss, reason = "image sizes are far below 2^24")]
        let values = [
            source.origin.x as f32,
            source.origin.y as f32,
            source.size.width as f32,
            source.size.height as f32,
        ];
        let [x, y] = self.scale;
        [values[0] * x, values[1] * y, values[2] * x, values[3] * y]
    }

    fn levels(&self) -> u32 {
        self.texture.mip_level_count()
    }
}

impl Textures {
    pub(crate) fn new(device: &wgpu::Device, budget: Budget) -> Self {
        Self {
            budget,
            entries: HashMap::new(),
            bytes: 0,
            frame: 0,
            mipmaps: Mipmaps::new(device),
        }
    }

    pub(crate) fn get(&self, target: u64, image: ImageId) -> Option<&ImageTexture> {
        self.entries.get(&(target, image))
    }

    /// Bytes of texture memory taken.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Drops all cached textures belonging to `target` when its window closes.
    pub(crate) fn remove_target(&mut self, target: u64) {
        let mut freed = 0u64;
        self.entries.retain(|&(entry_target, _), texture| {
            if entry_target == target {
                freed += texture.bytes;
                false
            } else {
                true
            }
        });
        self.bytes = self.bytes.saturating_sub(freed);
    }

    /// Uploads what the scene shows and the textures lack, then drops what it does not show past
    /// the budget.
    pub(crate) fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        layout: &wgpu::BindGroupLayout,
        target: u64,
        scene: &Scene,
    ) {
        self.frame += 1;
        let shown = shown(scene);
        for image in &scene.images {
            let Some(&minified) = shown.get(&image.id) else {
                continue;
            };
            let key = (target, image.id);
            let current = self.entries.get(&key).is_some_and(|texture| {
                let scale = texture.scale[0].max(texture.scale[1]);
                texture.revision == image.revision
                    && (texture.levels() > 1 || !minified.needs_levels(scale))
            });
            if !current {
                let pixels = image.source.pixels();
                let made = pixels
                    .and_then(|pixels| self.upload(device, queue, layout, key, pixels, minified));
                match made {
                    Some(texture) => self.insert(
                        key,
                        ImageTexture {
                            revision: image.revision,
                            ..texture
                        },
                    ),
                    None => self.remove(key),
                }
            }
            if let Some(texture) = self.entries.get_mut(&key) {
                texture.shown = self.frame;
            }
        }
        self.evict();
    }

    fn insert(&mut self, key: TextureKey, texture: ImageTexture) {
        self.bytes += texture.bytes;
        if let Some(old) = self.entries.insert(key, texture) {
            self.bytes -= old.bytes;
        }
    }

    fn remove(&mut self, key: TextureKey) {
        if let Some(old) = self.entries.remove(&key) {
            self.bytes -= old.bytes;
        }
    }

    fn evict(&mut self) {
        if self.bytes <= self.budget.kept {
            return;
        }
        let mut hidden: Vec<(u64, TextureKey)> = (self.entries.iter())
            .filter(|(_, texture)| texture.shown != self.frame)
            .map(|(id, texture)| (texture.shown, *id))
            .collect();
        hidden.sort_unstable();
        for (_, id) in hidden {
            if self.bytes <= self.budget.kept {
                break;
            }
            self.remove(id);
        }
    }

    /// Makes a texture of `pixels`, reusing the image's old one when it has the same size. `None`
    /// when the pixels are not what they claim.
    fn upload(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        layout: &wgpu::BindGroupLayout,
        key: TextureKey,
        pixels: ImagePixels<'_>,
        minified: Minified,
    ) -> Option<ImageTexture> {
        let PixelSize { width, height } = pixels.size;
        let row = usize::try_from(width).ok()?.checked_mul(4)?;
        let rows = usize::try_from(height).ok()?;
        let needed = pixels
            .stride
            .checked_mul(rows.checked_sub(1)?)?
            .checked_add(row)?;
        if row == 0 || pixels.stride < row || pixels.data.len() < needed {
            return None;
        }
        let max = device.limits().max_texture_dimension_2d;
        let factor = reduction(pixels.size, max, self.budget.image);
        let reduced;
        let (size, stride, data) = if factor > 1 {
            reduced = reduce(pixels, factor);
            (reduced.0, reduced.1, reduced.2.as_slice())
        } else {
            (pixels.size, pixels.stride, pixels.data)
        };
        let factor_f = f32::from(u16::try_from(factor).unwrap_or(u16::MAX));
        let levels = if minified.needs_levels(1.0 / factor_f) {
            32 - size.width.max(size.height).leading_zeros()
        } else {
            1
        };
        let reusable = self.entries.remove(&key).filter(|old| {
            let extent = old.texture.size();
            (extent.width, extent.height, old.levels()) == (size.width, size.height, levels)
        });
        let (texture, bindings, bytes) = if let Some(old) = reusable {
            self.bytes -= old.bytes;
            (old.texture, old.bindings, old.bytes)
        } else {
            create(device, layout, size, levels)
        };
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(u32::try_from(stride).ok()?),
                rows_per_image: Some(size.height),
            },
            extent(size),
        );
        if levels > 1 {
            self.mipmaps.generate(device, queue, &texture);
        }
        #[expect(clippy::cast_precision_loss, reason = "image sizes are far below 2^24")]
        let scale = [
            size.width as f32 / width as f32,
            size.height as f32 / height as f32,
        ];
        Some(ImageTexture {
            revision: 0,
            texture,
            bindings,
            scale,
            bytes,
            shown: self.frame,
        })
    }
}

/// How far down an image is drawn anywhere, in image pixels per window pixel.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Minified(f32);

impl Minified {
    /// Whether a texture with `scale` texels per image pixel is drawn smaller than it is.
    fn needs_levels(self, scale: f32) -> bool {
        self.0 * scale > 1.0
    }
}

/// The images the scene shows, and how far down each is drawn.
fn shown(scene: &Scene) -> HashMap<ImageId, Minified> {
    let mut shown = HashMap::new();
    for placement in scene.surfaces.iter().flat_map(|surface| &surface.images) {
        let along = |source: u32, dest: u32| {
            #[expect(clippy::cast_precision_loss, reason = "image sizes are far below 2^24")]
            let ratio = source as f32 / dest.max(1) as f32;
            ratio
        };
        let ratio = along(placement.source.size.width, placement.dest.size.width).max(along(
            placement.source.size.height,
            placement.dest.size.height,
        ));
        let minified: &mut Minified = shown.entry(placement.image).or_default();
        minified.0 = minified.0.max(ratio);
    }
    shown
}

/// The smallest whole factor that brings an image within the device's size and the budget.
fn reduction(size: PixelSize, max: u32, budget: u64) -> u32 {
    let largest = size.width.max(size.height).max(1);
    (1..=largest)
        .find(|factor| {
            let (width, height) = (size.width.div_ceil(*factor), size.height.div_ceil(*factor));
            width <= max && height <= max && u64::from(width) * u64::from(height) * 4 <= budget
        })
        .unwrap_or(largest)
}

/// `pixels` with each `factor` by `factor` block averaged into one pixel, weighted by alpha so
/// transparent pixels lend no color.
fn reduce(pixels: ImagePixels<'_>, factor: u32) -> (PixelSize, usize, Vec<u8>) {
    let size = PixelSize {
        width: pixels.size.width.div_ceil(factor),
        height: pixels.size.height.div_ceil(factor),
    };
    let stride = size.width as usize * 4;
    let mut out = vec![0; stride * size.height as usize];
    let factor = factor as usize;
    let (width, height) = (pixels.size.width as usize, pixels.size.height as usize);
    for (y, row) in out.chunks_exact_mut(stride).enumerate() {
        for (x, pixel) in row.chunks_exact_mut(4).enumerate() {
            let mut sums = [0_u64; 4];
            let mut count = 0_u64;
            for source_y in y * factor..((y + 1) * factor).min(height) {
                let line = &pixels.data[source_y * pixels.stride..];
                for source_x in x * factor..((x + 1) * factor).min(width) {
                    let [red, green, blue, alpha] =
                        [0, 1, 2, 3].map(|channel| u64::from(line[source_x * 4 + channel]));
                    sums[0] += red * alpha;
                    sums[1] += green * alpha;
                    sums[2] += blue * alpha;
                    sums[3] += alpha;
                    count += 1;
                }
            }
            let alpha = sums[3];
            for (channel, sum) in pixel.iter_mut().zip(&sums[..3]) {
                *channel = u8::try_from(sum.checked_div(alpha).unwrap_or(0)).unwrap_or(u8::MAX);
            }
            pixel[3] = u8::try_from(alpha / count.max(1)).unwrap_or(u8::MAX);
        }
    }
    (size, stride, out)
}

/// A texture of `size` with `levels`, its bindings, and the bytes it takes.
fn create(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    size: PixelSize,
    levels: u32,
) -> (wgpu::Texture, wgpu::BindGroup, u64) {
    let drawn_into = if levels > 1 {
        wgpu::TextureUsages::RENDER_ATTACHMENT
    } else {
        wgpu::TextureUsages::empty()
    };
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("image"),
        size: extent(size),
        mip_level_count: levels,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | drawn_into,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let bindings = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("image"),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::TextureView(&view),
        }],
    });
    let base = u64::from(size.width) * u64::from(size.height) * 4;
    // A full chain of smaller levels adds a third.
    let bytes = if levels > 1 { base + base / 3 } else { base };
    (texture, bindings, bytes)
}

fn extent(size: PixelSize) -> wgpu::Extent3d {
    wgpu::Extent3d {
        width: size.width,
        height: size.height,
        depth_or_array_layers: 1,
    }
}

/// Fills the smaller levels of a texture from its first.
struct Mipmaps {
    layout: wgpu::BindGroupLayout,
    pipeline: wgpu::RenderPipeline,
}

impl Mipmaps {
    fn new(device: &wgpu::Device) -> Self {
        let module = device.create_shader_module(wgpu::include_wgsl!("mipmaps.wgsl"));
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("mipmap"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("mipmap"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("mipmap"),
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
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(FORMAT.into())],
            }),
            multiview_mask: None,
            cache: None,
        });
        Self { layout, pipeline }
    }

    fn generate(&self, device: &wgpu::Device, queue: &wgpu::Queue, texture: &wgpu::Texture) {
        let level = |level: u32| {
            texture.create_view(&wgpu::TextureViewDescriptor {
                base_mip_level: level,
                mip_level_count: Some(1),
                ..Default::default()
            })
        };
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("mipmaps"),
        });
        for target in 1..texture.mip_level_count() {
            let source = level(target - 1);
            let bindings = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("mipmap"),
                layout: &self.layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&source),
                }],
            });
            let view = level(target);
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("mipmap"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &bindings, &[]);
            pass.draw(0..3, 0..1);
        }
        queue.submit([encoder.finish()]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn too_large_images_are_scaled_down_by_the_least_whole_factor() {
        let size = |width, height| PixelSize { width, height };
        assert_eq!(reduction(size(4096, 4096), 8192, 64 << 20), 1);
        assert_eq!(reduction(size(4097, 4096), 8192, 64 << 20), 2);
        assert_eq!(reduction(size(10_000, 10), 8192, 64 << 20), 2);
    }

    #[test]
    fn scaling_down_averages_by_alpha() {
        // Opaque red beside transparent green: the green lends no color.
        let data = [255, 0, 0, 255, 0, 255, 0, 0];
        let pixels = ImagePixels {
            size: PixelSize {
                width: 2,
                height: 1,
            },
            stride: 8,
            data: &data,
        };
        let (size, _, out) = reduce(pixels, 2);
        assert_eq!((size.width, size.height), (1, 1));
        assert_eq!(out, [255, 0, 0, 127]);
    }
}
