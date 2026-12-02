//! Recolor tables, in one texture the image shader looks colors up in.
//!
//! Each row holds 256 colors. A table of channels is one row, its texel `v` the three channels'
//! values for `v`; a cube is its colors in order, row after row.

use std::collections::HashMap;

use crate::scene::{Recolor, RecolorId, RecolorTable, Scene};

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Uint;
/// Colors a row.
const ROW: u32 = 256;
const ROW_BYTES: usize = ROW as usize * 4;

/// Where a table is, as an image quad names it: its first row, and `0` for no table, `1` for one of
/// channels, or a cube's levels.
pub(crate) type Lookup = [u32; 2];

/// No recolor.
pub(crate) const NONE: Lookup = [0, 0];

/// The tables of a device.
pub(crate) struct Recolors {
    layout: wgpu::BindGroupLayout,
    pub(crate) bindings: wgpu::BindGroup,
    entries: HashMap<RecolorId, Lookup>,
}

impl Recolors {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("recolors"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Uint,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let bindings = bind(device, &layout, &texture(device, 1));
        Self {
            layout,
            bindings,
            entries: HashMap::new(),
        }
    }

    pub(crate) fn layout(&self) -> &wgpu::BindGroupLayout {
        &self.layout
    }

    /// Where `id` is, when the scene that was prepared has it.
    pub(crate) fn get(&self, id: RecolorId) -> Option<Lookup> {
        self.entries.get(&id).copied()
    }

    /// Holds the tables `scene` applies. Those it has stay; any it lacks lays out every table the
    /// scene applies again, and drops the rest.
    pub(crate) fn prepare(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, scene: &Scene) {
        let held = |recolor: &Recolor| self.entries.contains_key(&recolor.id);
        if scene.recolors.iter().all(held) {
            return;
        }
        let max = device.limits().max_texture_dimension_2d;
        let mut entries = HashMap::new();
        let mut texels: Vec<u8> = Vec::new();
        for recolor in &scene.recolors {
            let start = u32::try_from(texels.len() / ROW_BYTES).unwrap_or(u32::MAX);
            if let Some(kind) = append(recolor.source.table(), &mut texels, max - start) {
                entries.insert(recolor.id, [start, kind]);
            }
        }
        let rows = u32::try_from(texels.len() / ROW_BYTES).unwrap_or(u32::MAX);
        let atlas = texture(device, rows.max(1));
        if !texels.is_empty() {
            queue.write_texture(
                atlas.as_image_copy(),
                &texels,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(ROW * 4),
                    rows_per_image: None,
                },
                atlas.size(),
            );
        }
        self.bindings = bind(device, &self.layout, &atlas);
        self.entries = entries;
    }
}

/// Lays `table` out after `texels`, in whole rows, when it takes at most `room` rows. Its kind, as
/// [`Lookup`] holds it.
fn append(table: RecolorTable<'_>, texels: &mut Vec<u8>, room: u32) -> Option<u32> {
    match table {
        RecolorTable::Channels(channels) => {
            if room == 0 {
                return None;
            }
            let [red, green, blue] = channels;
            for ((r, g), b) in red.iter().zip(green).zip(blue) {
                texels.extend_from_slice(&[*r, *g, *b, 0]);
            }
            Some(1)
        }
        RecolorTable::Cube { levels, colors } => {
            let rows = colors.len().div_ceil(ROW_BYTES / 4);
            let whole = levels >= 2 && levels.checked_pow(3) == Some(colors.len());
            if !whole || u32::try_from(rows).map_or(true, |rows| rows > room) {
                return None;
            }
            let start = texels.len();
            for color in colors {
                texels.extend_from_slice(&[color[0], color[1], color[2], 0]);
            }
            texels.resize(start + rows * ROW_BYTES, 0);
            u32::try_from(levels).ok()
        }
    }
}

fn texture(device: &wgpu::Device, rows: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("recolors"),
        size: wgpu::Extent3d {
            width: ROW,
            height: rows,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

fn bind(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    atlas: &wgpu::Texture,
) -> wgpu::BindGroup {
    let view = atlas.create_view(&wgpu::TextureViewDescriptor::default());
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("recolors"),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::TextureView(&view),
        }],
    })
}
