//! Recolor tables, in one texture the image shader looks colors up in.
//!
//! Each row holds 256 colors. A table of channels is one row, its texel `v` the three channels'
//! values for `v`; a cube is its colors in order, row after row.
//!
//! When a split surface above carries a [`BackdropTransform`], image placements on lower surfaces
//! use a composed lookup table so both plain images and already-recolored images are dimmed or
//! tinted on the GPU in exact back-to-front order.

use std::collections::HashMap;

use crate::{
    blend,
    scene::{BackdropKey, BackdropTransform, Recolor, RecolorId, RecolorTable, Rgba, Scene},
};

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Uint;
/// Colors a row.
const ROW: u32 = 256;
const ROW_BYTES: usize = ROW as usize * 4;

/// Where a table is, as an image quad names it: its first row, and `0` for no table, `1` for one of
/// channels, or a cube's levels.
pub(crate) type Lookup = [u32; 2];

/// No recolor.
pub(crate) const NONE: Lookup = [0, 0];

/// Identifies one concrete GPU lookup table: an optional base recolor followed by zero or more
/// split-surface backdrop transforms applied in back-to-front order.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    base: Option<RecolorId>,
    backdrops: Vec<BackdropKey>,
}

/// The tables of a device.
pub(crate) struct Recolors {
    layout: wgpu::BindGroupLayout,
    pub(crate) bindings: wgpu::BindGroup,
    entries: HashMap<Key, Lookup>,
    surface_plain: Vec<Lookup>,
    surface_recolored: HashMap<(usize, RecolorId), Lookup>,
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
            surface_plain: Vec::new(),
            surface_recolored: HashMap::new(),
        }
    }

    pub(crate) fn layout(&self) -> &wgpu::BindGroupLayout {
        &self.layout
    }

    /// Lookup for plain (un-recolored) pixels of images on `surface`.
    pub(crate) fn plain_for_surface(&self, surface: usize) -> Lookup {
        self.surface_plain.get(surface).copied().unwrap_or(NONE)
    }

    /// Lookup for pixels of images on `surface` already carrying recolor `id`.
    pub(crate) fn for_surface(&self, surface: usize, id: RecolorId) -> Option<Lookup> {
        self.surface_recolored.get(&(surface, id)).copied()
    }

    /// Holds the tables `scene` applies, composing with any split-surface backdrops above each
    /// surface that draws images. Those it already has stay; any it lacks lays out every table the
    /// scene applies again and drops the rest.
    pub(crate) fn prepare(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, scene: &Scene) {
        let by_id: HashMap<RecolorId, &Recolor> = scene
            .recolors
            .iter()
            .map(|recolor| (recolor.id, recolor))
            .collect();

        let mut needed: Vec<(Key, Vec<BackdropTransform>)> = Vec::new();
        let mut seen: HashMap<Key, usize> = HashMap::new();
        let mut plain_keys: Vec<Option<Key>> = vec![None; scene.surfaces.len()];
        let mut recolor_keys: Vec<(usize, RecolorId, Key)> = Vec::new();

        for (surface_idx, surface) in scene.surfaces.iter().enumerate() {
            if surface.images.is_empty() {
                continue;
            }
            let above = blend::backdrops_above(scene, surface_idx);
            let above_keys: Vec<BackdropKey> =
                above.iter().copied().map(BackdropTransform::key).collect();

            if !above_keys.is_empty() {
                let key = Key {
                    base: None,
                    backdrops: above_keys.clone(),
                };
                if !seen.contains_key(&key) {
                    seen.insert(key.clone(), needed.len());
                    needed.push((key.clone(), above.clone()));
                }
                plain_keys[surface_idx] = Some(key);
            }

            for placement in &surface.images {
                for area in &placement.recolored {
                    if !by_id.contains_key(&area.recolor) {
                        continue;
                    }
                    let key = Key {
                        base: Some(area.recolor),
                        backdrops: above_keys.clone(),
                    };
                    if !seen.contains_key(&key) {
                        seen.insert(key.clone(), needed.len());
                        needed.push((key.clone(), above.clone()));
                    }
                    recolor_keys.push((surface_idx, area.recolor, key));
                }
            }
        }

        if !needed.iter().all(|(key, _)| self.entries.contains_key(key)) {
            let max = device.limits().max_texture_dimension_2d;
            let mut entries = HashMap::with_capacity(needed.len());
            let mut texels: Vec<u8> = Vec::new();
            for (key, above) in &needed {
                let start = u32::try_from(texels.len() / ROW_BYTES).unwrap_or(u32::MAX);
                let room = max.saturating_sub(start);
                let kind = match (key.base, above.is_empty()) {
                    (None, false) => {
                        let channels = backdrop_channels(above);
                        append(RecolorTable::Channels(&channels), &mut texels, room)
                    }
                    (None, true) => None,
                    (Some(id), true) => by_id
                        .get(&id)
                        .and_then(|recolor| append(recolor.source.table(), &mut texels, room)),
                    (Some(id), false) => by_id.get(&id).and_then(|recolor| {
                        append_composed(recolor.source.table(), above, &mut texels, room)
                    }),
                };
                if let Some(kind) = kind {
                    entries.insert(key.clone(), [start, kind]);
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

        self.surface_plain.clear();
        self.surface_plain.resize(scene.surfaces.len(), NONE);
        for (surface_idx, key) in plain_keys.into_iter().enumerate() {
            if let Some(key) = key
                && let Some(&lookup) = self.entries.get(&key)
            {
                self.surface_plain[surface_idx] = lookup;
            }
        }

        self.surface_recolored.clear();
        for (surface_idx, id, key) in recolor_keys {
            if let Some(&lookup) = self.entries.get(&key) {
                self.surface_recolored.insert((surface_idx, id), lookup);
            }
        }
    }
}

fn backdrop_channels(backdrops: &[BackdropTransform]) -> [[u8; 256]; 3] {
    let mut channels = [[0u8; 256]; 3];
    for value in 0..=255u8 {
        let Rgba([r, g, b, _]) =
            blend::apply_backdrop_list(backdrops, Rgba([value, value, value, 255]));
        let idx = usize::from(value);
        channels[0][idx] = r;
        channels[1][idx] = g;
        channels[2][idx] = b;
    }
    channels
}

fn append_composed(
    table: RecolorTable<'_>,
    backdrops: &[BackdropTransform],
    texels: &mut Vec<u8>,
    room: u32,
) -> Option<u32> {
    match table {
        RecolorTable::Channels([red, green, blue]) => {
            let mut composed = [[0u8; 256]; 3];
            for idx in 0..256 {
                let Rgba([r, g, b, _]) = blend::apply_backdrop_list(
                    backdrops,
                    Rgba([red[idx], green[idx], blue[idx], 255]),
                );
                composed[0][idx] = r;
                composed[1][idx] = g;
                composed[2][idx] = b;
            }
            append(RecolorTable::Channels(&composed), texels, room)
        }
        RecolorTable::Cube { levels, colors } => {
            let composed: Vec<[u8; 3]> = colors
                .iter()
                .map(|&[r, g, b]| {
                    let Rgba([r, g, b, _]) =
                        blend::apply_backdrop_list(backdrops, Rgba([r, g, b, 255]));
                    [r, g, b]
                })
                .collect();
            append(
                RecolorTable::Cube {
                    levels,
                    colors: &composed,
                },
                texels,
                room,
            )
        }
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
