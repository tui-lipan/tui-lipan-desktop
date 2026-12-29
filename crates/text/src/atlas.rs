//! Packing glyph images into bounded pages of pixels.

use etagere::{AllocId, AtlasAllocator, size2};
use lru::LruCache;

use crate::geometry::{PixelOffset, PixelRect, PixelSize};
use crate::glyph::{GlyphFormat, GlyphImage, GlyphKey};

/// Empty pixels kept right of and below every glyph, so filtered sampling never reads a neighbor.
const GUTTER: u32 = 1;

/// How much an [`Atlas`] may hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtlasLimits {
    /// The size of every page.
    pub page: PixelSize,
    pub pages: u16,
}

/// Where a glyph is in an [`Atlas`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtlasSlot {
    pub page: u16,
    pub rect: PixelRect,
    /// The glyph's [`GlyphImage::offset`].
    pub offset: PixelOffset,
}

/// Why a glyph was not stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AtlasError {
    /// Every glyph that could be evicted is used by the current frame. Draw what is placed, then
    /// call [`Atlas::begin_frame`] and go on.
    #[error("the atlas is full of glyphs the current frame uses")]
    Full,
    #[error("the glyph is larger than an atlas page")]
    TooLarge,
    #[error("the glyph's format is not the atlas's format")]
    WrongFormat,
}

/// CPU-side glyph pages of one format. The renderer mirrors [`Atlas::take_dirty`] to the GPU.
///
/// When the pages are full, the least recently used glyphs make room. Glyphs used since the last
/// [`Atlas::begin_frame`] stay where they are.
pub struct Atlas {
    format: GlyphFormat,
    limits: AtlasLimits,
    pages: Vec<Page>,
    entries: LruCache<GlyphKey, Entry>,
    frame: u64,
}

struct Page {
    allocator: AtlasAllocator,
    pixels: Vec<u8>,
    dirty: Option<PixelRect>,
}

struct Entry {
    slot: AtlasSlot,
    allocation: AllocId,
    frame: u64,
}

impl Atlas {
    /// An empty atlas. Pages are allocated when they are first needed.
    pub fn new(format: GlyphFormat, limits: AtlasLimits) -> Self {
        Self {
            format,
            limits,
            pages: Vec::new(),
            entries: LruCache::unbounded(),
            frame: 0,
        }
    }

    pub fn format(&self) -> GlyphFormat {
        self.format
    }

    pub fn limits(&self) -> AtlasLimits {
        self.limits
    }

    pub fn page_count(&self) -> u16 {
        u16::try_from(self.pages.len()).unwrap_or(u16::MAX)
    }

    /// The pixels of a page, rows tightly packed.
    pub fn page(&self, page: u16) -> Option<&[u8]> {
        self.pages
            .get(usize::from(page))
            .map(|page| page.pixels.as_slice())
    }

    /// Starts a frame: glyphs used before it may be evicted.
    pub fn begin_frame(&mut self) {
        self.frame += 1;
    }

    /// The slot of a stored glyph, marking it used by the current frame.
    pub fn get(&mut self, key: GlyphKey) -> Option<AtlasSlot> {
        let entry = self.entries.get_mut(&key)?;
        entry.frame = self.frame;
        Some(entry.slot)
    }

    /// Stores a glyph, evicting others if needed.
    pub fn insert(&mut self, key: GlyphKey, image: &GlyphImage) -> Result<AtlasSlot, AtlasError> {
        if image.format != self.format {
            return Err(AtlasError::WrongFormat);
        }
        if let Some(slot) = self.get(key) {
            return Ok(slot);
        }
        let padded = PixelSize {
            width: image.size.width.saturating_add(GUTTER),
            height: image.size.height.saturating_add(GUTTER),
        };
        if padded.width > self.limits.page.width || padded.height > self.limits.page.height {
            return Err(AtlasError::TooLarge);
        }
        let (page, allocation, origin) = self.allocate(padded)?;
        let slot = AtlasSlot {
            page,
            rect: PixelRect {
                origin,
                size: image.size,
            },
            offset: image.offset,
        };
        self.pages[usize::from(page)].store(
            self.limits.page.width,
            self.format,
            origin,
            padded,
            image,
        );
        self.entries.put(
            key,
            Entry {
                slot,
                allocation,
                frame: self.frame,
            },
        );
        Ok(slot)
    }

    /// The area of each page that changed since the last call.
    pub fn take_dirty(&mut self) -> impl Iterator<Item = (u16, PixelRect)> {
        (0..)
            .zip(&mut self.pages)
            .filter_map(|(index, page)| Some((index, page.dirty.take()?)))
    }

    /// Forgets every glyph and page, for a lost device or a new scale.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.pages.clear();
    }

    fn allocate(&mut self, size: PixelSize) -> Result<(u16, AllocId, PixelOffset), AtlasError> {
        for index in 0..self.page_count() {
            if let Some((id, origin)) = self.pages[usize::from(index)].allocate(size) {
                return Ok((index, id, origin));
            }
        }
        if self.page_count() < self.limits.pages {
            let index = self.page_count();
            self.pages.push(Page::new(self.limits.page, self.format));
            return self.pages[usize::from(index)]
                .allocate(size)
                .map(|(id, origin)| (index, id, origin))
                .ok_or(AtlasError::TooLarge);
        }
        while let Some((_, oldest)) = self.entries.peek_lru() {
            if oldest.frame == self.frame {
                break;
            }
            let Some((_, oldest)) = self.entries.pop_lru() else {
                break;
            };
            let page = oldest.slot.page;
            self.pages[usize::from(page)]
                .allocator
                .deallocate(oldest.allocation);
            if let Some((id, origin)) = self.pages[usize::from(page)].allocate(size) {
                return Ok((page, id, origin));
            }
        }
        Err(AtlasError::Full)
    }
}

impl Page {
    fn new(size: PixelSize, format: GlyphFormat) -> Self {
        let bytes = size.width as usize * size.height as usize * bytes_per_pixel(format);
        Self {
            allocator: AtlasAllocator::new(size2(
                size.width.try_into().unwrap_or(i32::MAX),
                size.height.try_into().unwrap_or(i32::MAX),
            )),
            pixels: vec![0; bytes],
            dirty: None,
        }
    }

    fn allocate(&mut self, size: PixelSize) -> Option<(AllocId, PixelOffset)> {
        let size = size2(size.width.try_into().ok()?, size.height.try_into().ok()?);
        let allocation = self.allocator.allocate(size)?;
        let min = allocation.rectangle.min;
        Some((allocation.id, PixelOffset { x: min.x, y: min.y }))
    }

    /// Copies an image in and clears the gutter around it.
    fn store(
        &mut self,
        page_width: u32,
        format: GlyphFormat,
        origin: PixelOffset,
        padded: PixelSize,
        image: &GlyphImage,
    ) {
        let bytes = bytes_per_pixel(format);
        let pitch = page_width as usize * bytes;
        let row = image.size.width as usize * bytes;
        let padded_row = padded.width as usize * bytes;
        let left = origin.x.unsigned_abs() as usize * bytes;
        let top = origin.y.unsigned_abs() as usize;
        for y in 0..padded.height as usize {
            let start = (top + y) * pitch + left;
            let target = &mut self.pixels[start..start + padded_row];
            target.fill(0);
            if let Some(source) = image.pixels.get(y * row..(y + 1) * row) {
                target[..row].copy_from_slice(source);
            }
        }
        let changed = PixelRect {
            origin,
            size: padded,
        };
        self.dirty = Some(match self.dirty {
            Some(dirty) => union(dirty, changed),
            None => changed,
        });
    }
}

fn bytes_per_pixel(format: GlyphFormat) -> usize {
    match format {
        GlyphFormat::Mask => 1,
        GlyphFormat::Color => 4,
    }
}

fn union(a: PixelRect, b: PixelRect) -> PixelRect {
    let x = a.origin.x.min(b.origin.x);
    let y = a.origin.y.min(b.origin.y);
    let right = a.origin.x.saturating_add_unsigned(a.size.width);
    let right = right.max(b.origin.x.saturating_add_unsigned(b.size.width));
    let bottom = a.origin.y.saturating_add_unsigned(a.size.height);
    let bottom = bottom.max(b.origin.y.saturating_add_unsigned(b.size.height));
    PixelRect {
        origin: PixelOffset { x, y },
        size: PixelSize {
            width: right.abs_diff(x),
            height: bottom.abs_diff(y),
        },
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::glyph::{FaceId, Fit, GlyphSource};

    fn key(glyph: u32) -> GlyphKey {
        GlyphKey {
            epoch: 0,
            halo: None,
            source: GlyphSource::Font {
                face: FaceId(0),
                glyph,
                fit: Fit::Natural,
            },
        }
    }

    fn image(value: u8) -> GlyphImage {
        GlyphImage {
            format: GlyphFormat::Mask,
            size: PixelSize {
                width: 15,
                height: 15,
            },
            offset: PixelOffset::default(),
            pixels: vec![value; 225],
        }
    }

    fn atlas() -> Atlas {
        Atlas::new(
            GlyphFormat::Mask,
            AtlasLimits {
                page: PixelSize {
                    width: 64,
                    height: 64,
                },
                pages: 1,
            },
        )
    }

    /// Fills the atlas until it refuses, and returns how many glyphs it took.
    fn fill(atlas: &mut Atlas) -> u32 {
        let mut count = 0;
        while atlas.insert(key(count), &image(255)).is_ok() {
            count += 1;
            assert!(count < 1000, "the atlas is not bounded");
        }
        count
    }

    #[test]
    fn slots_never_overlap() {
        let mut atlas = atlas();
        let count = fill(&mut atlas);
        assert!(count >= 8, "only {count} glyphs packed");
        let mut owners = HashMap::new();
        for glyph in 0..count {
            let slot = atlas.get(key(glyph)).unwrap();
            for y in 0..15 {
                for x in 0..15 {
                    let pixel = (slot.rect.origin.x + x, slot.rect.origin.y + y);
                    assert_eq!(owners.insert(pixel, glyph), None);
                }
            }
        }
    }

    #[test]
    fn eviction_takes_the_least_recent_and_spares_the_current_frame() {
        let mut atlas = atlas();
        let count = fill(&mut atlas);
        assert_eq!(atlas.insert(key(900), &image(1)), Err(AtlasError::Full));

        atlas.begin_frame();
        for glyph in (0..count).filter(|glyph| *glyph != 1) {
            atlas.get(key(glyph)).unwrap();
        }
        let slot = atlas.insert(key(900), &image(1)).unwrap();
        assert_eq!(atlas.get(key(1)), None);
        assert!(
            (0..count)
                .filter(|g| *g != 1)
                .all(|g| atlas.get(key(g)).is_some())
        );
        // The evicted glyph's pixels are replaced, and the gutter is cleared.
        let start = slot.rect.origin.y.unsigned_abs() as usize * 64
            + slot.rect.origin.x.unsigned_abs() as usize;
        let mut row = [1; 16];
        row[15] = 0;
        assert_eq!(atlas.page(0).unwrap()[start..start + 16], row);
    }

    #[test]
    fn dirty_covers_exactly_what_was_stored() {
        let mut atlas = atlas();
        let first = atlas.insert(key(0), &image(9)).unwrap();
        let dirty: Vec<_> = atlas.take_dirty().collect();
        assert_eq!(
            dirty,
            [(
                0,
                PixelRect {
                    origin: first.rect.origin,
                    size: PixelSize {
                        width: 16,
                        height: 16
                    }
                }
            )]
        );
        atlas.insert(key(0), &image(9)).unwrap();
        assert_eq!(atlas.take_dirty().count(), 0);
    }
}
