//! Glyph images on the GPU: the text crate's atlases, mirrored into textures.

use std::collections::HashMap;

use tui_lipan_desktop_text::{
    Atlas, AtlasError, AtlasLimits, AtlasSlot, CellMetrics, Fonts, GlyphFormat, GlyphKey,
    PixelOffset, PixelRect, PixelSize,
};

use crate::layout::Extent;

/// How much the atlases may hold.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Budget {
    /// A page is at least this large on each side.
    pub(crate) min_page: u32,
    pub(crate) mask_pages: u16,
    pub(crate) color_pages: u16,
}

impl Budget {
    /// 8 MiB of masks and 16 MiB of color glyphs, more when cells are huge.
    pub(crate) const DEFAULT: Self = Self {
        min_page: 1024,
        mask_pages: 8,
        color_pages: 4,
    };
}

/// Measured glyphs remembered before starting over.
const MAX_MEASURED: usize = 1 << 16;

/// A glyph image in an atlas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Sprite {
    pub(crate) format: GlyphFormat,
    pub(crate) page: u16,
    /// From the image's top-left texel to the window's top-left pixel, once placed.
    pub(crate) texel: PixelOffset,
}

/// Every glyph the atlas could evict is used by what is about to be drawn. Draw it, then start
/// another batch.
#[derive(Debug)]
pub(crate) struct Full;

#[derive(Clone, Copy)]
pub(crate) struct Measurement {
    pub(crate) extent: Extent,
    format: GlyphFormat,
    pinned: Option<Pinned>,
}

/// Atlas entries touched since `begin()` stay pinned until the next batch.
/// Keep only the page and origin needed to draw each glyph.
#[derive(Clone, Copy)]
struct Pinned {
    batch: u64,
    page: u16,
    origin: PixelOffset,
}

impl Pinned {
    fn new(batch: u64, slot: AtlasSlot) -> Self {
        Self {
            batch,
            page: slot.page,
            origin: slot.rect.origin,
        }
    }
}

pub(crate) struct Glyphs {
    batch: u64,
    page: u32,
    budget: Budget,
    max_page: u32,
    masks: Pages,
    colors: Pages,
    measured: HashMap<GlyphKey, Option<Measurement>, foldhash::fast::RandomState>,
}

struct Pages {
    atlas: Atlas,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
}

impl Glyphs {
    pub(crate) fn new(device: &wgpu::Device, budget: Budget) -> Self {
        let max_page = device.limits().max_texture_dimension_2d;
        let page = budget.min_page.min(max_page);
        Self {
            page,
            budget,
            max_page,
            masks: Pages::new(device, GlyphFormat::Mask, page, budget.mask_pages),
            colors: Pages::new(device, GlyphFormat::Color, page, budget.color_pages),
            measured: HashMap::default(),
            batch: 0,
        }
    }

    pub(crate) fn views(&self) -> [&wgpu::TextureView; 2] {
        [&self.masks.view, &self.colors.view]
    }

    /// Ensures the atlas pages are large enough for `metrics`.
    ///
    /// Keeps existing cached glyphs across windows at the same or different scales (keys carry
    /// their font+scale epoch), reallocating pages only when a larger page dimension is required.
    /// Returns whether the textures were replaced.
    pub(crate) fn fit(&mut self, device: &wgpu::Device, metrics: &CellMetrics) -> bool {
        let cell = metrics.cell.width.max(metrics.cell.height);
        let needed = cell
            .saturating_mul(4)
            .checked_next_power_of_two()
            .unwrap_or(u32::MAX)
            .clamp(self.budget.min_page.min(self.max_page), self.max_page);
        if needed <= self.page {
            return false;
        }
        let budget = self.budget;
        self.page = needed;
        self.masks = Pages::new(device, GlyphFormat::Mask, needed, budget.mask_pages);
        self.colors = Pages::new(device, GlyphFormat::Color, needed, budget.color_pages);
        self.measured.clear();
        true
    }

    /// Starts a batch: glyphs of earlier ones may be evicted.
    pub(crate) fn begin(&mut self) {
        self.batch += 1;
        self.masks.atlas.begin_frame();
        self.colors.atlas.begin_frame();
    }

    /// Which atlas holds a glyph and where its ink is relative to its cell. `None` for no ink.
    #[inline]
    pub(crate) fn measure(&mut self, fonts: &mut Fonts, key: GlyphKey) -> Option<Measurement> {
        if let Some(known) = self.measured.get(&key) {
            return *known;
        }
        self.measure_uncached(fonts, key)
    }

    fn measure_uncached(&mut self, fonts: &mut Fonts, key: GlyphKey) -> Option<Measurement> {
        if self.measured.len() >= MAX_MEASURED {
            self.measured.clear();
        }
        let image = fonts
            .rasterize(key)
            .filter(|image| image.size.width > 0 && image.size.height > 0);
        let measured = image.map(|image| {
            let extent = Extent {
                offset: image.offset,
                size: image.size,
            };
            // Stored now so that drawing does not rasterize it again. When there is no room,
            // drawing makes some.
            let slot = self.pages(image.format).atlas.insert(key, &image).ok();
            Measurement {
                extent,
                format: image.format,
                pinned: slot.map(|slot| Pinned::new(self.batch, slot)),
            }
        });
        self.measured.insert(key, measured);
        measured
    }

    /// Place a measured glyph at `at`. Its format survives atlas eviction, but its slot may move.
    #[inline]
    pub(crate) fn sprite(
        &mut self,
        fonts: &mut Fonts,
        key: GlyphKey,
        measured: Measurement,
        at: PixelOffset,
    ) -> Result<Option<Sprite>, Full> {
        let format = measured.format;
        let location = if let Some(pinned) = measured.pinned.filter(|p| p.batch == self.batch) {
            pinned
        } else {
            let Some(pinned) = self.pin(fonts, key, measured)? else {
                return Ok(None);
            };
            pinned
        };
        Ok(Some(Sprite {
            format,
            page: location.page,
            texel: PixelOffset {
                x: location.origin.x.saturating_sub(at.x),
                y: location.origin.y.saturating_sub(at.y),
            },
        }))
    }

    /// Look up the slot only on the first use of a glyph in this batch.
    fn pin(
        &mut self,
        fonts: &mut Fonts,
        key: GlyphKey,
        mut measured: Measurement,
    ) -> Result<Option<Pinned>, Full> {
        let format = measured.format;
        let atlas = &mut self.pages(format).atlas;
        let slot = if let Some(slot) = atlas.get(key) {
            slot
        } else {
            let Some(image) = fonts.rasterize(key) else {
                return Ok(None);
            };
            match atlas.insert(key, &image) {
                Ok(slot) => slot,
                Err(AtlasError::Full) => return Err(Full),
                Err(AtlasError::TooLarge | AtlasError::WrongFormat) => return Ok(None),
            }
        };
        let pinned = Pinned::new(self.batch, slot);
        measured.pinned = Some(pinned);
        self.measured.insert(key, Some(measured));
        Ok(Some(pinned))
    }

    /// Brings the textures up to date. Returns whether one was replaced.
    pub(crate) fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) -> bool {
        let masks = self.masks.upload(device, queue);
        self.colors.upload(device, queue) || masks
    }

    fn pages(&mut self, format: GlyphFormat) -> &mut Pages {
        match format {
            GlyphFormat::Mask => &mut self.masks,
            GlyphFormat::Color => &mut self.colors,
        }
    }
}

impl Pages {
    fn new(device: &wgpu::Device, format: GlyphFormat, page: u32, pages: u16) -> Self {
        let limits = AtlasLimits {
            page: PixelSize {
                width: page,
                height: page,
            },
            pages,
        };
        let (texture, view) = texture(device, format, limits, 0);
        Self {
            atlas: Atlas::new(format, limits),
            texture,
            view,
        }
    }

    fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) -> bool {
        let count = self.atlas.page_count();
        let replaced = u32::from(count) > self.texture.depth_or_array_layers();
        if replaced {
            let (format, limits) = (self.atlas.format(), self.atlas.limits());
            (self.texture, self.view) = texture(device, format, limits, count);
        }
        let mut dirty: Vec<(u16, PixelRect)> = self.atlas.take_dirty().collect();
        if replaced {
            let whole = PixelRect {
                origin: PixelOffset::default(),
                size: self.atlas.limits().page,
            };
            dirty = (0..count).map(|page| (page, whole)).collect();
        }
        for (page, rect) in dirty {
            self.write(queue, page, rect);
        }
        replaced
    }

    fn write(&self, queue: &wgpu::Queue, page: u16, rect: PixelRect) {
        let Some(pixels) = self.atlas.page(page) else {
            return;
        };
        let bytes = match self.atlas.format() {
            GlyphFormat::Mask => 1,
            GlyphFormat::Color => 4,
        };
        let pitch = self.atlas.limits().page.width * bytes;
        let (x, y) = (rect.origin.x.unsigned_abs(), rect.origin.y.unsigned_abs());
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.texture,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x,
                    y,
                    z: u32::from(page),
                },
                aspect: wgpu::TextureAspect::All,
            },
            pixels,
            wgpu::TexelCopyBufferLayout {
                offset: u64::from(y) * u64::from(pitch) + u64::from(x) * u64::from(bytes),
                bytes_per_row: Some(pitch),
                rows_per_image: None,
            },
            wgpu::Extent3d {
                width: rect.size.width,
                height: rect.size.height,
                depth_or_array_layers: 1,
            },
        );
    }
}

/// A texture with at least `pages` layers.
fn texture(
    device: &wgpu::Device,
    format: GlyphFormat,
    limits: AtlasLimits,
    pages: u16,
) -> (wgpu::Texture, wgpu::TextureView) {
    // Never one layer: wgpu's GL backend makes that a plain texture, which a shader array cannot
    // read.
    let layers = u32::from(pages).next_power_of_two().max(2);
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("glyphs"),
        size: wgpu::Extent3d {
            width: limits.page.width,
            height: limits.page.height,
            depth_or_array_layers: layers,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: match format {
            GlyphFormat::Mask => wgpu::TextureFormat::R8Unorm,
            GlyphFormat::Color => wgpu::TextureFormat::Rgba8UnormSrgb,
        },
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::D2Array),
        ..Default::default()
    });
    (texture, view)
}
