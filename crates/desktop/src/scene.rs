#[cfg(feature = "native-render")]
mod native;

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;

use tui_lipan::capture::{CellModifiers, CursorShape as HostCursorShape, UnderlineStyle};
use tui_lipan::host::{
    BackdropChannels as HostBackdropChannels, BackdropTransform as HostBackdropTransform, CellRow,
    Damage as HostDamage, Hyperlink, ImagePlane as HostImagePlane, ImageRecolor, ImageRevision,
    ImageScene, ImageSource as HostImageSource, ImageSourceKey, PixelRect as HostPixelRect,
    PresentationFrame, RecolorKey, RecolorTable as HostRecolorTable, Surface as HostSurface,
    SurfaceGlass, SurfaceId as HostSurfaceId,
};
use tui_lipan::style::Color;
use tui_lipan_desktop_render::{
    BackdropTransform, BackgroundRun, Cursor, CursorShape, Damage as RenderDamage, Decoration,
    DecorationKind, Glyph, Image, ImageId, ImagePixels, ImagePlacement, ImagePlane, ImageSource,
    PixelPoint, Recolor, RecolorArea, RecolorId, RecolorSource, RecolorTable, Rgba, Row, Scene,
    Surface as RenderSurface, SurfaceId as RenderSurfaceId, SurfaceShadow,
};
use tui_lipan_desktop_text::{FaceStyle, Fonts, PixelOffset, PixelRect, PixelSize, ShapeCell};

use crate::palette::{Palette, with_alpha};
use crate::translucency::{self, Translucency, TranslucentCells};

/// A contiguous range of cells in one row that share an OSC 8 hyperlink.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HyperlinkRun {
    pub columns: Range<u16>,
    pub hyperlink: Hyperlink,
}

struct RetainedFrame {
    scene: Scene,
    /// Per-surface hyperlink runs, keyed by `RenderSurfaceId` and indexed by row.
    hyperlinks: HashMap<RenderSurfaceId, Vec<Vec<HyperlinkRun>>>,
    generation: u64,
}

/// Converts [`PresentationFrame`]s into retained [`Scene`]s with row-level damage.
///
/// Cell text, backgrounds, underlines, strikethroughs, cursor, surface geometry, images and OSC 8
/// hyperlink runs are tracked incrementally per surface. A surface's images are converted only
/// when the frame says they changed.
pub struct FrameScene {
    palette: Palette,
    #[cfg(feature = "native-render")]
    hits: HashMap<RenderSurfaceId, Vec<native::LineHit>>,
    #[cfg(feature = "native-render")]
    protection: tui_lipan_desktop_render::LabelProtection,
    surface_ids: HashMap<HostSurfaceId, RenderSurfaceId>,
    next_surface_id: u64,
    images: Images,
    retained: Option<RetainedFrame>,
    focused: bool,
    background_opacity: f32,
    translucent_cells: TranslucentCells,
    content_origin: PixelOffset,
    last_converted_rows: usize,
    last_converted_cells: usize,
}

impl FrameScene {
    pub fn new(palette: Palette) -> Self {
        Self {
            palette,
            #[cfg(feature = "native-render")]
            hits: HashMap::new(),
            #[cfg(feature = "native-render")]
            protection: tui_lipan_desktop_render::LabelProtection::default(),
            surface_ids: HashMap::new(),
            next_surface_id: 1,
            images: Images::default(),
            retained: None,
            focused: true,
            background_opacity: 1.0,
            translucent_cells: TranslucentCells::default(),
            content_origin: PixelOffset { x: 0, y: 0 },
            last_converted_rows: 0,
            last_converted_cells: 0,
        }
    }

    /// Translate the cell grid and all its retained overlays into the native content area.
    #[allow(clippy::cast_precision_loss)]
    pub(crate) fn set_content_origin(&mut self, [x, y]: [u32; 2]) -> bool {
        let next = PixelOffset {
            x: i32::try_from(x).unwrap_or(i32::MAX),
            y: i32::try_from(y).unwrap_or(i32::MAX),
        };
        if next == self.content_origin {
            return false;
        }
        let dx = next.x.saturating_sub(self.content_origin.x);
        let dy = next.y.saturating_sub(self.content_origin.y);
        self.content_origin = next;
        if let Some(retained) = &mut self.retained {
            for surface in &mut retained.scene.surfaces {
                surface.origin.x += dx as f32;
                surface.origin.y += dy as f32;
                surface.clip.origin.x = surface.clip.origin.x.saturating_add(dx);
                surface.clip.origin.y = surface.clip.origin.y.saturating_add(dy);
            }
        }
        true
    }

    /// Sets the opacity (`0.0..=1.0`) applied to the default window background.
    pub fn set_background_opacity(&mut self, opacity: f32) -> bool {
        let clamped = if opacity.is_finite() {
            opacity.clamp(0.0, 1.0)
        } else {
            1.0
        };
        if self.background_opacity.to_bits() == clamped.to_bits() {
            return false;
        }
        self.background_opacity = clamped;
        self.invalidate();
        true
    }

    /// Sets which cell backgrounds [`Self::set_background_opacity`] makes translucent.
    pub fn set_translucent_cells(&mut self, cells: TranslucentCells) -> bool {
        if self.translucent_cells == cells {
            return false;
        }
        self.translucent_cells = cells;
        self.invalidate();
        true
    }

    /// Number of surface rows converted during the most recent [`Self::update`].
    pub fn last_converted_rows(&self) -> usize {
        self.last_converted_rows
    }

    /// Number of cells converted during the most recent [`Self::update`].
    pub fn last_converted_cells(&self) -> usize {
        self.last_converted_cells
    }

    pub fn palette(&self) -> &Palette {
        &self.palette
    }

    pub fn set_palette(&mut self, palette: Palette) -> bool {
        if self.palette == palette {
            return false;
        }
        self.palette = palette;
        self.invalidate();
        true
    }

    pub fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
    }

    /// Discards the retained scene so the next frame converts every surface in full.
    pub fn invalidate(&mut self) {
        self.retained = None;
    }

    /// Marks every retained surface as needing a full GPU repaint without discarding its rows.
    pub fn mark_full_damage(&mut self) {
        if let Some(retained) = &mut self.retained {
            for surface in &mut retained.scene.surfaces {
                surface.damage = RenderDamage::Full;
            }
        }
    }

    /// Updates the retained scene's target pixel size without discarding its converted rows.
    ///
    /// Returns `true` when a retained scene existed and its pixel size changed (for example, on a
    /// sub-cell window resize that left the cell grid unchanged).
    pub(crate) fn set_size(&mut self, size: PixelSize) -> bool {
        let Some(retained) = &mut self.retained else {
            return false;
        };
        if retained.scene.size == size {
            return false;
        }
        retained.scene.size = size;
        true
    }

    /// Generation of the most recently converted frame, if retained.
    pub fn generation(&self) -> Option<u64> {
        self.retained.as_ref().map(|retained| retained.generation)
    }

    /// Converts `frame` into the retained [`Scene`] at `size`, updating only damaged rows where
    /// possible.
    pub fn update(&mut self, fonts: &mut Fonts, frame: &PresentationFrame<'_>, size: PixelSize) {
        self.last_converted_rows = 0;
        self.last_converted_cells = 0;

        let frame_bg = frame.background.map_or(self.palette.background, |color| {
            self.palette.resolve(color, self.palette.background, false)
        });
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "background_opacity is clamped to 0.0..=1.0"
        )]
        let background_alpha = (self.background_opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
        let background = Rgba(with_alpha(frame_bg, background_alpha));
        let metrics = fonts.metrics();

        let mut previous = self
            .retained
            .take()
            .filter(|retained| {
                retained.scene.size == size
                    && retained.scene.metrics == metrics
                    && retained.scene.background == background
            })
            .map(|mut retained| {
                retained
                    .scene
                    .surfaces
                    .into_iter()
                    .map(|surface| {
                        let links = retained.hyperlinks.remove(&surface.id).unwrap_or_default();
                        (surface.id, (surface, links))
                    })
                    .collect::<HashMap<_, _>>()
            })
            .unwrap_or_default();

        let mut surfaces = Vec::with_capacity(frame.surfaces.len());
        let mut hyperlinks = HashMap::with_capacity(frame.surfaces.len());
        let mut live_ids = HashSet::with_capacity(frame.surfaces.len());

        #[cfg(feature = "native-render")]
        let mut translucency =
            Translucency::new(self.translucent_cells, frame_bg, background_alpha);

        self.images.begin();
        for (index, host_surface) in frame.surfaces.iter().enumerate() {
            live_ids.insert(host_surface.id);
            let render_id = self.render_surface_id(host_surface.id);
            let allow_transparency = index > 0;
            let prev = previous.remove(&render_id);
            let (mut surface, links) = self.convert_surface(
                fonts,
                host_surface,
                render_id,
                frame_bg,
                background_alpha,
                allow_transparency,
                prev,
            );
            #[cfg(feature = "native-render")]
            self.update_primitives(
                fonts,
                host_surface.primitives,
                host_surface.glass.map(|g| g.cells),
                frame_bg,
                &mut translucency,
                &mut surface,
            );
            if host_surface.images_changed || surface.damage == RenderDamage::Full {
                surface.images = self.images.convert(host_surface.images);
            } else {
                self.images.keep(&surface.images);
            }
            surfaces.push(surface);
            hyperlinks.insert(render_id, links);
        }
        let (images, recolors) = self.images.finish();

        self.surface_ids.retain(|id, _| live_ids.contains(id));

        #[cfg(feature = "native-render")]
        self.hits
            .retain(|id, _| surfaces.iter().any(|surface| surface.id == *id));
        let cursor = self.convert_cursor(frame, frame_bg);
        let scene = Scene {
            size,
            metrics,
            background,
            surfaces,
            cursor,
            images,
            recolors,
        };
        #[cfg(feature = "native-render")]
        let scene = {
            let mut scene = scene;
            self.protection.resolve(&mut scene);
            scene
        };
        self.retained = Some(RetainedFrame {
            scene,
            hyperlinks,
            generation: frame.generation,
        });
    }

    pub fn scene(&self) -> Option<&Scene> {
        self.retained.as_ref().map(|retained| &retained.scene)
    }

    /// Marks the retained scene's surface damage as accepted by the renderer.
    pub fn submitted(&mut self) {
        if let Some(retained) = &mut self.retained {
            for surface in &mut retained.scene.surfaces {
                surface.damage = RenderDamage::None;
            }
        }
    }

    /// Coalesced OSC 8 hyperlink runs for one row of a surface.
    pub fn hyperlinks(&self, surface: HostSurfaceId, row: u16) -> &[HyperlinkRun] {
        let Some(&render_id) = self.surface_ids.get(&surface) else {
            return &[];
        };
        self.retained
            .as_ref()
            .and_then(|retained| retained.hyperlinks.get(&render_id))
            .and_then(|rows| rows.get(usize::from(row)))
            .map_or(&[], Vec::as_slice)
    }

    /// Hyperlink covering `(column, row)` on `surface`, if any.
    pub fn hyperlink_at(
        &self,
        surface: HostSurfaceId,
        column: u16,
        row: u16,
    ) -> Option<&Hyperlink> {
        let runs = self.hyperlinks(surface, row);
        let after = runs.partition_point(|run| run.columns.start <= column);
        let run = runs.get(after.checked_sub(1)?)?;
        run.columns.contains(&column).then_some(&run.hyperlink)
    }

    fn render_surface_id(&mut self, host_id: HostSurfaceId) -> RenderSurfaceId {
        if let Some(&id) = self.surface_ids.get(&host_id) {
            return id;
        }
        let id = RenderSurfaceId(self.next_surface_id);
        self.next_surface_id = self.next_surface_id.saturating_add(1);
        self.surface_ids.insert(host_id, id);
        id
    }

    fn convert_surface_chrome(
        &self,
        host: &HostSurface<'_>,
    ) -> (Option<BackdropTransform>, f32, Option<SurfaceShadow>) {
        let backdrop = host.backdrop.map(|transform| match transform {
            HostBackdropTransform::Dim(amount) => BackdropTransform::Dim(amount),
            HostBackdropTransform::Tint { color, amount } => BackdropTransform::Tint {
                color: self.palette.resolve(color, self.palette.foreground, false),
                amount,
            },
        });
        let corner_radius = if host.corner_radius.is_finite() {
            host.corner_radius.max(0.0)
        } else {
            0.0
        };
        let shadow = host.shadow.map(|shadow| SurfaceShadow {
            offset: PixelPoint {
                x: shadow.offset_x,
                y: shadow.offset_y,
            },
            blur: shadow.blur.max(0.0),
            spread: shadow.spread,
            color: self
                .palette
                .resolve(shadow.color, self.palette.background, false),
            opacity: shadow.opacity.clamp(0.0, 1.0),
        });
        (backdrop, corner_radius, shadow)
    }

    /// A host rect in window pixels, past the content origin.
    fn window_rect(&self, rect: tui_lipan::host::PixelRect) -> PixelRect {
        PixelRect {
            origin: PixelOffset {
                x: rect.x.saturating_add(self.content_origin.x),
                y: rect.y.saturating_add(self.content_origin.y),
            },
            size: PixelSize {
                width: rect.width,
                height: rect.height,
            },
        }
    }

    #[allow(clippy::cast_precision_loss)]
    #[allow(clippy::too_many_arguments)]
    fn convert_surface(
        &mut self,
        fonts: &mut Fonts,
        host: &HostSurface<'_>,
        id: RenderSurfaceId,
        frame_bg: [u8; 3],
        background_alpha: u8,
        allow_transparency: bool,
        previous: Option<(RenderSurface, Vec<Vec<HyperlinkRun>>)>,
    ) -> (RenderSurface, Vec<Vec<HyperlinkRun>>) {
        let columns = host.cells.width();
        let height = host.cells.height();
        let origin = PixelPoint {
            x: host.origin.x.saturating_add(self.content_origin.x) as f32,
            y: host.origin.y.saturating_add(self.content_origin.y) as f32,
        };
        let clip = self.window_rect(host.clip);
        let shadow_clip = host.shadow_clip.map(|rect| self.window_rect(rect));
        let chrome_box = host.chrome_box.map(|rect| self.window_rect(rect));
        let opacity = host.opacity.clamp(0.0, 1.0);
        let (backdrop, corner_radius, shadow) = self.convert_surface_chrome(host);
        let backdrop_text = host.backdrop_channels == HostBackdropChannels::All;

        let count = usize::from(height);
        let mut converter = RowConverter {
            palette: &self.palette,
            frame_bg,
            translucency: Translucency::new(self.translucent_cells, frame_bg, background_alpha),
            allow_transparency,
            glass: host.glass,
            fonts,
            run: ShapeRun::default(),
            placed: Vec::new(),
            strikethrough: Vec::new(),
        };

        // A full repaint changes what to read, but the row allocations are
        // still useful when the geometry is unchanged.
        let (mut rows, mut links, images, primitives, damage) = match previous {
            Some((surface, links))
                if surface.columns == columns
                    && surface.rows.len() == count
                    && links.len() == count =>
            {
                (
                    surface.rows,
                    links,
                    surface.images,
                    surface.primitives,
                    host.damage,
                )
            }
            _ => (
                vec![Row::default(); count],
                vec![Vec::new(); count],
                Vec::new(),
                Vec::new(),
                HostDamage::Full,
            ),
        };
        let mut convert = |y: u16| {
            let index = usize::from(y);
            converter.convert(host.cells.row(y), &mut rows[index], &mut links[index]);
            self.last_converted_rows += 1;
            self.last_converted_cells += usize::from(columns);
        };
        let damage = match damage {
            HostDamage::Full => {
                for y in 0..height {
                    convert(y);
                }
                RenderDamage::Full
            }
            HostDamage::Rows(damaged) => {
                let mut dirty = Vec::with_capacity(damaged.len());
                for change in damaged {
                    debug_assert!(
                        dirty.last().is_none_or(|&prev| change.row > prev),
                        "Damage::Rows must be strictly ordered top-down without duplicates"
                    );
                    if change.row < height && dirty.last().is_none_or(|&prev| change.row > prev) {
                        convert(change.row);
                        dirty.push(change.row);
                    }
                }
                if dirty.is_empty() {
                    RenderDamage::None
                } else {
                    RenderDamage::Rows(dirty)
                }
            }
        };

        let surface = RenderSurface {
            id,
            origin,
            clip,
            opacity,
            backdrop,
            backdrop_text,
            corner_radius,
            shadow,
            shadow_clip,
            chrome_box,
            columns,
            rows,
            images,
            primitives,
            damage,
        };
        (surface, links)
    }

    fn convert_cursor(&self, frame: &PresentationFrame<'_>, frame_bg: [u8; 3]) -> Option<Cursor> {
        let cursor = frame.cursor?;
        let host_surface = frame
            .surfaces
            .iter()
            .find(|surface| surface.id == cursor.surface)?;
        if cursor.column >= host_surface.cells.width() || cursor.row >= host_surface.cells.height()
        {
            return None;
        }
        let render_surface = *self.surface_ids.get(&cursor.surface)?;

        let mut col = cursor.column;
        let mut cell = host_surface.cells.cell(col, cursor.row)?;
        while cell.is_continuation() {
            col = col.checked_sub(1)?;
            cell = host_surface.cells.cell(col, cursor.row)?;
        }
        let columns = col..col.saturating_add(cell.width().max(1));
        let colors = self.palette.cell_ref(cell, frame_bg);
        let [r, g, b, _] = colors.fg;
        let shape = match cursor.shape {
            Some(HostCursorShape::Block) => CursorShape::Block {
                text: Rgba(colors.bg),
            },
            Some(HostCursorShape::Bar) => CursorShape::Bar,
            Some(HostCursorShape::Underline) => CursorShape::Underline,
            None if self.focused => CursorShape::Block {
                text: Rgba(colors.bg),
            },
            Some(HostCursorShape::HollowBlock) | None => CursorShape::Hollow,
        };
        let color = Rgba(with_alpha(
            self.palette
                .resolve(cursor.color.unwrap_or(Color::Reset), [r, g, b], false),
            255,
        ));
        Some(Cursor {
            surface: render_surface,
            row: cursor.row,
            columns,
            shape,
            color,
        })
    }
}

/// The images of the scene and their recolors, and the ids the renderer knows them by.
#[derive(Default)]
struct Images {
    /// Every image a frame showed lately. One that comes back keeps its id and, with the same
    /// pixels, its revision, so the renderer may still have its texture.
    ids: HashMap<ImageSourceKey, Known>,
    /// Counts ids and revisions given.
    given: u64,
    frames: u64,
    /// Those the scene shows, with their pixels.
    shown: HashMap<ImageId, Image>,
    /// Being collected for the frame being converted.
    next: HashMap<ImageId, Image>,
    /// Every recolor a frame applied lately, with the last frame that did.
    recolor_ids: HashMap<RecolorKey, (RecolorId, u64)>,
    /// Those the scene applies, with their tables.
    recolors: HashMap<RecolorId, Recolor>,
    /// Being collected for the frame being converted.
    next_recolors: HashMap<RecolorId, Recolor>,
}

/// Ids kept for images no frame shows, past those it shows.
const RETIRED_IMAGE_IDS: usize = 256;

/// What an image is known by.
struct Known {
    id: ImageId,
    host: ImageRevision,
    revision: u64,
    /// The last frame that showed it.
    seen: u64,
}

impl Images {
    fn begin(&mut self) {
        self.frames += 1;
        self.next.clear();
        self.next_recolors.clear();
    }

    /// The placements of `images`, taking the pixels of each image the scene did not have.
    fn convert(&mut self, images: ImageScene<'_>) -> Vec<ImagePlacement> {
        let mut placements = Vec::with_capacity(images.placements().len());
        for placement in images.placements() {
            let (id, revision) = self.id(placement.source, placement.revision);
            let known = (self.shown.get(&id))
                .filter(|image| image.revision == revision)
                .cloned();
            let image = known.or_else(|| {
                let source = images.source(placement.source)?;
                Some(Image {
                    id,
                    revision,
                    source: Rc::new(HostPixels(source)),
                })
            });
            if let Some(image) = image {
                self.next.insert(id, image);
            }
            let recolored = placement
                .recolored
                .map_or(&[][..], |id| images.recoloring(id));
            let recolored = recolored
                .iter()
                .filter_map(|area| {
                    let recolor = self.recolor(area.recolor, images)?;
                    Some(RecolorArea {
                        area: pixel_rect(area.rect),
                        recolor,
                    })
                })
                .collect();
            placements.push(ImagePlacement {
                image: id,
                source: pixel_rect(placement.source_rect),
                dest: pixel_rect(placement.dest),
                visible: images
                    .region(placement.visible)
                    .iter()
                    .copied()
                    .map(pixel_rect)
                    .collect(),
                plane: match placement.plane {
                    HostImagePlane::BelowText => ImagePlane::BelowText,
                    HostImagePlane::AboveText => ImagePlane::AboveText,
                },
                recolored,
            });
        }
        placements
    }

    /// The id of a recolor `images` names, taking its table when the scene did not have it.
    fn recolor(&mut self, key: RecolorKey, images: ImageScene<'_>) -> Option<RecolorId> {
        let given = &mut self.given;
        let (id, seen) = self.recolor_ids.entry(key).or_insert_with(|| {
            *given += 1;
            (RecolorId(*given), 0)
        });
        *seen = self.frames;
        let id = *id;
        let recolor = match self.recolors.get(&id) {
            Some(recolor) => recolor.clone(),
            None => Recolor {
                id,
                source: Rc::new(HostRecolor(images.recolor(key)?)),
            },
        };
        self.next_recolors.insert(id, recolor);
        Some(id)
    }

    /// Keeps showing the images of `placements`, as the scene had them.
    fn keep(&mut self, placements: &[ImagePlacement]) {
        for placement in placements {
            if let Some(image) = self.shown.get(&placement.image) {
                self.next.insert(placement.image, image.clone());
            }
            for area in &placement.recolored {
                if let Some(recolor) = self.recolors.get(&area.recolor) {
                    self.next_recolors.insert(area.recolor, recolor.clone());
                }
            }
        }
    }

    /// The images and recolors of the converted frame.
    fn finish(&mut self) -> (Vec<Image>, Vec<Recolor>) {
        self.recolors = std::mem::take(&mut self.next_recolors);
        let applied = self.recolors.len();
        if self.recolor_ids.len() > applied + RETIRED_IMAGE_IDS {
            let mut seen: Vec<u64> = self.recolor_ids.values().map(|(_, seen)| *seen).collect();
            seen.sort_unstable();
            let cut = seen[seen.len() - applied - RETIRED_IMAGE_IDS];
            self.recolor_ids.retain(|_, (_, seen)| *seen >= cut);
        }
        let mut recolors: Vec<Recolor> = self.recolors.values().cloned().collect();
        recolors.sort_unstable_by_key(|recolor| recolor.id);
        self.shown = std::mem::take(&mut self.next);
        let shown = self.shown.len();
        if self.ids.len() > shown + RETIRED_IMAGE_IDS {
            let mut seen: Vec<u64> = self.ids.values().map(|known| known.seen).collect();
            seen.sort_unstable();
            let cut = seen[seen.len() - shown - RETIRED_IMAGE_IDS];
            self.ids.retain(|_, known| known.seen >= cut);
        }
        let mut images: Vec<Image> = self.shown.values().cloned().collect();
        images.sort_unstable_by_key(|image| image.id);
        (images, recolors)
    }

    /// The id and revision the renderer knows an image by.
    fn id(&mut self, key: ImageSourceKey, host: ImageRevision) -> (ImageId, u64) {
        let given = &mut self.given;
        let mut give = || {
            *given += 1;
            *given
        };
        let known = self.ids.entry(key).or_insert_with(|| Known {
            id: ImageId(give()),
            host,
            revision: 0,
            seen: 0,
        });
        if known.revision == 0 || known.host != host {
            known.host = host;
            known.revision = give();
        }
        known.seen = self.frames;
        (known.id, known.revision)
    }
}

/// The pixels of a frame's image, kept while the scene shows it.
struct HostPixels(HostImageSource);

impl ImageSource for HostPixels {
    fn pixels(&self) -> Option<ImagePixels<'_>> {
        let pixels = self.0.pixels()?;
        Some(ImagePixels {
            size: PixelSize {
                width: pixels.width(),
                height: pixels.height(),
            },
            stride: pixels.stride(),
            data: pixels.data(),
        })
    }
}

/// A frame's recolor, kept while the scene applies it.
struct HostRecolor(ImageRecolor);

impl RecolorSource for HostRecolor {
    fn table(&self) -> RecolorTable<'_> {
        match self.0.table() {
            HostRecolorTable::Channels(channels) => RecolorTable::Channels(channels),
            HostRecolorTable::Cube(colors) => RecolorTable::Cube {
                levels: HostRecolorTable::CUBE_LEVELS,
                colors,
            },
        }
    }
}

fn pixel_rect(rect: HostPixelRect) -> PixelRect {
    PixelRect {
        origin: PixelOffset {
            x: rect.x,
            y: rect.y,
        },
        size: PixelSize {
            width: rect.width,
            height: rect.height,
        },
    }
}

/// Shape input borrows the frame. Reuse the scratch vectors across its rows.
struct RowConverter<'a, 'frame> {
    palette: &'a Palette,
    frame_bg: [u8; 3],
    translucency: Translucency,
    allow_transparency: bool,
    glass: Option<SurfaceGlass>,
    fonts: &'a mut Fonts,
    run: ShapeRun<'frame>,
    placed: Vec<tui_lipan_desktop_text::PlacedGlyph>,
    strikethrough: Vec<Decoration>,
}

impl<'frame> RowConverter<'_, 'frame> {
    fn convert(
        &mut self,
        cells: CellRow<'frame>,
        row: &mut Row,
        hyperlinks: &mut Vec<HyperlinkRun>,
    ) {
        row.backgrounds.clear();
        row.glyphs.clear();
        row.decorations.clear();
        hyperlinks.clear();
        let run = &mut self.run;
        run.style = None;
        let mut column = 0u16;
        for cell in cells {
            let current_col = column;
            column = column.saturating_add(1);
            if cell.is_continuation() {
                continue;
            }
            if self.allow_transparency && cell.is_transparent() {
                run.flush(self.fonts, &mut self.placed, row);
                run.style = None;
                continue;
            }
            let width_u16 = cell.width().max(1);
            let width = u8::try_from(width_u16).unwrap_or(u8::MAX);
            let columns = current_col..current_col.saturating_add(width_u16);
            let mods = cell.modifiers();
            let colors = self.palette.resolve_cell(
                cell.fg(),
                cell.bg(),
                cell.underline_color(),
                mods,
                self.frame_bg,
            );
            let [r, g, b, _] = colors.bg;
            // A reversed cell's background is its text color.
            let glass = (self.glass).filter(|glass| !mods.reverse && glass.cells == cell.bg());
            let bg = if let Some(glass) = glass {
                let color = self.palette.resolve(glass.color, self.frame_bg, false);
                Rgba(with_alpha(color, self.translucency.alpha(color)))
            } else if mods.reverse {
                Rgba(colors.bg)
            } else {
                Rgba(with_alpha([r, g, b], self.translucency.alpha([r, g, b])))
            };

            add_background(row, columns.clone(), bg, glass.map(glass_coverage));
            if let Some(link) = cell.hyperlink() {
                add_hyperlink(hyperlinks, columns.clone(), link);
            }

            if mods.hidden {
                run.flush(self.fonts, &mut self.placed, row);
                run.style = None;
                continue;
            }

            let style = face_style(mods);
            let fg = if translucency::is_fill(cell.symbol()) {
                let [r, g, b, _] = colors.fg;
                Rgba(with_alpha([r, g, b], self.translucency.alpha([r, g, b])))
            } else {
                Rgba(colors.fg)
            };
            if let Some(underline) = mods.underline {
                add_decoration(
                    &mut row.decorations,
                    columns.clone(),
                    underline_kind(underline),
                    Rgba(colors.underline),
                );
            }
            if mods.strikethrough {
                add_decoration(
                    &mut self.strikethrough,
                    columns,
                    DecorationKind::Strikethrough,
                    fg,
                );
            }
            if run.style != Some((style, fg)) {
                run.flush(self.fonts, &mut self.placed, row);
                run.style = Some((style, fg));
            }
            run.cells.push(ShapeCell {
                column: current_col,
                width,
                grapheme: cell.symbol(),
                style,
            });
        }
        run.flush(self.fonts, &mut self.placed, row);
        row.decorations.append(&mut self.strikethrough);
    }
}

const fn face_style(mods: CellModifiers) -> FaceStyle {
    match (mods.bold, mods.italic) {
        (false, false) => FaceStyle::Regular,
        (true, false) => FaceStyle::Bold,
        (false, true) => FaceStyle::Italic,
        (true, true) => FaceStyle::BoldItalic,
    }
}

#[derive(Default)]
struct ShapeRun<'a> {
    style: Option<(FaceStyle, Rgba)>,
    cells: Vec<ShapeCell<'a>>,
}

impl ShapeRun<'_> {
    fn flush(
        &mut self,
        fonts: &mut Fonts,
        placed: &mut Vec<tui_lipan_desktop_text::PlacedGlyph>,
        row: &mut Row,
    ) {
        if let Some((_, color)) = self.style {
            fonts.shape(&self.cells, placed);
            row.glyphs
                .extend(placed.drain(..).map(|placed| Glyph { placed, color }));
            self.cells.clear();
        }
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to a byte"
)]
fn glass_coverage(glass: SurfaceGlass) -> u8 {
    (glass.alpha.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn add_background(row: &mut Row, columns: Range<u16>, color: Rgba, glass: Option<u8>) {
    if let Some(last) = row.backgrounds.last_mut()
        && last.columns.end == columns.start
        && last.color == color
        && last.glass == glass
    {
        last.columns.end = columns.end;
        return;
    }
    row.backgrounds.push(BackgroundRun {
        columns,
        color,
        glass,
    });
}

fn add_hyperlink(runs: &mut Vec<HyperlinkRun>, columns: Range<u16>, link: &Hyperlink) {
    if let Some(last) = runs.last_mut()
        && last.columns.end == columns.start
        && &last.hyperlink == link
    {
        last.columns.end = columns.end;
        return;
    }
    runs.push(HyperlinkRun {
        columns,
        hyperlink: link.clone(),
    });
}

const fn underline_kind(style: UnderlineStyle) -> DecorationKind {
    match style {
        UnderlineStyle::Single => DecorationKind::Underline,
        UnderlineStyle::Double => DecorationKind::DoubleUnderline,
        UnderlineStyle::Curly => DecorationKind::CurlyUnderline,
        UnderlineStyle::Dotted => DecorationKind::DottedUnderline,
        UnderlineStyle::Dashed => DecorationKind::DashedUnderline,
    }
}

fn add_decoration(
    runs: &mut Vec<Decoration>,
    columns: Range<u16>,
    kind: DecorationKind,
    color: Rgba,
) {
    if let Some(previous) = runs.last_mut()
        && previous.columns.end == columns.start
        && previous.kind == kind
        && previous.color == color
    {
        previous.columns.end = columns.end;
        return;
    }
    runs.push(Decoration {
        columns,
        kind,
        color,
    });
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tui_lipan::automation::ClockMode;
    use tui_lipan::host::{
        HostEvent, HostProfile, HostedApp, PixelSize as HostPixelSize, PresentOutcome, Wait,
    };
    use tui_lipan::prelude::*;
    use tui_lipan_desktop_text::{FontConfig, ScaleFactor};

    use super::*;

    pub(super) fn test_fonts() -> Fonts {
        Fonts::with_font_data(
            FontConfig::default(),
            ScaleFactor(1.0),
            [include_bytes!("../../text/tests/fonts/JetBrainsMono-Regular.ttf").to_vec()],
        )
        .expect("embedded test font")
    }

    #[cfg(feature = "native-render")]
    #[test]
    #[allow(clippy::cast_precision_loss)]
    fn shaped_label_moves_hit_targets_and_restores_the_grid_on_removal() {
        use tui_lipan::host::{
            HostPointer, HostPointerKind, NativeAlign, NativeFont, NativePrimitive, NativeRect,
            NativeSpan,
        };
        use tui_lipan_desktop_render::PrimitiveInk;
        let mut fonts = test_fonts();
        let PixelSize { width, height } = fonts.metrics().cell;
        let mut hosted = HostedApp::new(
            App::new(),
            CounterApp,
            (),
            controlled_profile(20, 4, HostPixelSize { width, height }),
            (),
        )
        .expect("host");
        hosted.advance().expect("advance");
        let size = PixelSize {
            width: 20 * width,
            height: 4 * height,
        };
        let mut scene = FrameScene::new(Palette::default());
        let commands = [NativePrimitive::Text {
            rect: NativeRect::new((10 * width) as f32, height as f32, 64.0, height as f32),
            clip: NativeRect::new(0.0, 0.0, size.width as f32, size.height as f32),
            replace: Some(NativeRect::new(0.0, 0.0, (2 * width) as f32, height as f32)),
            text: "He".to_owned(),
            backdrop: None,
            font: NativeFont::Mono,
            color: Color::White,
            bold: false,
            italic: false,
            size: 12.0,
            align: NativeAlign::Left,
            spans: vec![NativeSpan {
                start: 1,
                color: Color::Rgb(1, 2, 3),
                background: None,
                bold: true,
                italic: true,
                font: NativeFont::Mono,
            }],
        }];
        let mut frame = hosted.frame().expect("frame").expect("present");
        frame.surfaces[0].primitives = &commands;
        scene.update(&mut fonts, &frame, size);
        let rendered = &scene.scene().expect("scene").surfaces[0];
        let PrimitiveInk::Text { row, glyphs, .. } = &rendered.primitives[0].ink else {
            panic!("text expected")
        };
        assert_eq!((*row, glyphs[0].placed.column), (1, 10));
        assert_eq!(glyphs[0].placed.offset.x, 0);
        assert_eq!(glyphs[1].color, Rgba([1, 2, 3, 255]));
        assert_eq!(rendered.rows[0].glyphs[0].placed.column, 2);
        let mut pointer = HostPointer::new(HostPointerKind::Moved, 10, 1);
        pointer.sub_cell = Some((0, 2));
        let HostEvent::Pointer(mapped) = scene.remap_pointer(HostEvent::Pointer(pointer)) else {
            panic!("pointer expected")
        };
        assert_eq!((mapped.column, mapped.sub_cell), (0, Some((0, 2))));
        frame.surfaces[0].primitives = &[];
        scene.update(&mut fonts, &frame, size);
        assert!(scene.hits.is_empty());
        assert_eq!(
            scene.scene().expect("scene").surfaces[0].rows[0].glyphs[0]
                .placed
                .column,
            0
        );
    }

    struct CounterApp;

    impl Component for CounterApp {
        type Message = ();
        type Properties = ();
        type State = u32;

        fn create_state(&self, (): &()) -> u32 {
            0
        }

        fn update(&mut self, (): (), _ctx: &mut Context<Self>) -> Update {
            Update::none()
        }

        fn on_key(&mut self, key: KeyEvent, ctx: &mut Context<Self>) -> KeyUpdate {
            if key.code == KeyCode::Char('+') {
                ctx.state += 1;
                return KeyUpdate::handled(Update::render());
            }
            KeyUpdate::unhandled(Update::none())
        }

        fn view(&self, ctx: &Context<Self>) -> Element {
            VStack::new()
                .child(Text::new("Header row"))
                .child(Text::new(format!("Count: {}", ctx.state)))
                .child(Text::new("Footer row"))
                .into()
        }
    }

    fn controlled_profile(columns: u16, rows: u16, cell: HostPixelSize) -> HostProfile {
        let mut profile = HostProfile::new(columns, rows, cell);
        profile.clock = ClockMode::Controlled;
        profile
    }

    #[test]
    fn partial_row_damage_converts_only_changed_rows_and_matches_full_render() {
        let mut fonts = test_fonts();
        let metrics = fonts.metrics();
        let host_cell = HostPixelSize {
            width: metrics.cell.width,
            height: metrics.cell.height,
        };
        let mut hosted = HostedApp::new(
            App::new(),
            CounterApp,
            (),
            controlled_profile(20, 4, host_cell),
            (),
        )
        .expect("hosted app");

        let size = PixelSize {
            width: 20 * metrics.cell.width,
            height: 4 * metrics.cell.height,
        };
        let mut scene = FrameScene::new(Palette::default());

        assert_eq!(hosted.advance().expect("advance"), Wait::Now);
        let gen1 = {
            let frame = hosted.frame().expect("frame").expect("first frame");
            scene.update(&mut fonts, &frame, size);
            assert_eq!(scene.last_converted_rows, 4);
            assert_eq!(
                scene.scene().expect("scene").surfaces[0].damage,
                RenderDamage::Full
            );
            frame.generation
        };
        scene.submitted();
        hosted.presented(gen1, PresentOutcome::Presented);

        hosted.advance_clock(Duration::from_millis(50));
        hosted.dispatch(HostEvent::Key(KeyEvent::new(
            KeyCode::Char('+'),
            KeyMods::NONE,
        )));
        assert_eq!(hosted.advance().expect("advance"), Wait::Now);

        let gen2 = {
            let frame = hosted.frame().expect("frame").expect("second frame");
            scene.update(&mut fonts, &frame, size);
            assert_eq!(scene.last_converted_rows, 1);
            assert_eq!(
                scene.scene().expect("scene").surfaces[0].damage,
                RenderDamage::Rows(vec![1])
            );
            let incremental_rows = scene.scene().expect("scene").surfaces[0].rows.clone();
            scene.invalidate();
            scene.update(&mut fonts, &frame, size);
            assert_eq!(scene.last_converted_rows, 4);
            assert_eq!(
                incremental_rows,
                scene.scene().expect("scene").surfaces[0].rows
            );
            frame.generation
        };
        hosted.presented(gen2, PresentOutcome::Presented);
    }

    struct CursorApp;

    impl Component for CursorApp {
        type Message = String;
        type Properties = ();
        type State = String;

        fn create_state(&self, (): &()) -> String {
            String::from("ab")
        }

        fn update(&mut self, msg: String, ctx: &mut Context<Self>) -> Update {
            ctx.state = msg;
            Update::render()
        }

        fn view(&self, ctx: &Context<Self>) -> Element {
            Input::new(ctx.state.clone())
                .on_change(
                    ctx.link()
                        .callback(|event: InputEvent| event.value.to_string()),
                )
                .into()
        }
    }

    #[test]
    fn cursor_reflects_focus_and_frame_background_is_resolved() {
        let mut fonts = test_fonts();
        let metrics = fonts.metrics();
        let host_cell = HostPixelSize {
            width: metrics.cell.width,
            height: metrics.cell.height,
        };
        let bg = Color::Rgb(16, 24, 32);
        let mut hosted = HostedApp::new(
            App::new().focus_policy(FocusPolicy::Auto).background(bg),
            CursorApp,
            (),
            controlled_profile(20, 3, host_cell),
            (),
        )
        .expect("hosted app");
        let size = PixelSize {
            width: 20 * metrics.cell.width,
            height: 3 * metrics.cell.height,
        };
        let mut scene = FrameScene::new(Palette::default());

        assert_eq!(hosted.advance().expect("advance"), Wait::Now);
        let gen1 = {
            let frame = hosted.frame().expect("frame").expect("initial frame");
            scene.set_focused(true);
            scene.update(&mut fonts, &frame, size);
            let rendered = scene.scene().expect("scene");
            assert_eq!(rendered.background, Rgba([16, 24, 32, 255]));
            assert!(rendered.cursor.is_some());
            scene.set_content_origin([8, 24]);
            let rendered = scene.scene().expect("translated scene");
            assert_eq!(rendered.surfaces[0].origin, PixelPoint { x: 8.0, y: 24.0 });
            assert_eq!(
                rendered.surfaces[0].clip.origin,
                PixelOffset { x: 8, y: 24 }
            );
            assert_eq!(rendered.background, Rgba([16, 24, 32, 255]));

            frame.generation
        };
        hosted.presented(gen1, PresentOutcome::Presented);

        hosted.advance_clock(Duration::from_millis(50));
        hosted.dispatch(HostEvent::Focus(false));
        assert_eq!(hosted.advance().expect("advance"), Wait::Now);
        if let Some(frame) = hosted.frame().expect("frame") {
            scene.set_focused(false);
            scene.update(&mut fonts, &frame, size);
            if let Some(cursor) = &scene.scene().expect("scene").cursor {
                assert!(matches!(
                    cursor.shape,
                    CursorShape::Hollow
                        | CursorShape::Bar
                        | CursorShape::Underline
                        | CursorShape::Block { .. }
                ));
            }
            let gen_id = frame.generation;
            drop(frame);
            hosted.presented(gen_id, PresentOutcome::Presented);
        }
    }

    /// The cursor, as the window would draw it, of an `Input` holding `value` after `keys`.
    fn cursor_after(value: &'static str, keys: &[KeyCode]) -> Cursor {
        struct WideApp(&'static str);
        impl Component for WideApp {
            type Message = String;
            type Properties = ();
            type State = String;

            fn create_state(&self, (): &()) -> String {
                self.0.to_owned()
            }

            fn update(&mut self, msg: String, ctx: &mut Context<Self>) -> Update {
                ctx.state = msg;
                Update::render()
            }

            fn view(&self, ctx: &Context<Self>) -> Element {
                Input::new(ctx.state.clone())
                    .on_change(
                        ctx.link()
                            .callback(|event: InputEvent| event.value.to_string()),
                    )
                    .into()
            }
        }

        let mut fonts = test_fonts();
        let metrics = fonts.metrics();
        let host_cell = HostPixelSize {
            width: metrics.cell.width,
            height: metrics.cell.height,
        };
        let mut hosted = HostedApp::new(
            App::new().focus_policy(FocusPolicy::Auto),
            WideApp(value),
            (),
            controlled_profile(20, 3, host_cell),
            (),
        )
        .expect("hosted app");
        let size = PixelSize {
            width: 20 * metrics.cell.width,
            height: 3 * metrics.cell.height,
        };
        let mut scene = FrameScene::new(Palette::default());
        scene.set_focused(true);
        let mut cursor = None;
        for key in std::iter::once(None).chain(keys.iter().map(Some)) {
            if let Some(&code) = key {
                hosted.dispatch(HostEvent::Key(KeyEvent::new(code, KeyMods::NONE)));
            }
            while hosted.advance().expect("advance") == Wait::Now {
                let Some(frame) = hosted.frame().expect("frame") else {
                    continue;
                };
                scene.update(&mut fonts, &frame, size);
                cursor.clone_from(&scene.scene().expect("scene").cursor);
                let generation = frame.generation;
                drop(frame);
                scene.submitted();
                hosted.presented(generation, PresentOutcome::Presented);
            }
        }
        cursor.expect("a cursor")
    }

    /// Every shape is drawn over `columns`, so a cursor on a wide glyph covers both of its cells.
    #[test]
    fn a_cursor_on_a_wide_glyph_covers_both_of_its_cells() {
        // The input's text starts at column 2.
        assert_eq!(cursor_after("日本", &[KeyCode::Home]).columns, 2..4);
        assert_eq!(
            cursor_after("日本", &[KeyCode::Home, KeyCode::Right]).columns,
            4..6
        );
        assert_eq!(cursor_after("日本", &[]).columns, 6..7, "past the text");
    }

    struct StyledApp;

    impl Component for StyledApp {
        type Message = ();
        type Properties = ();
        type State = ();

        fn create_state(&self, (): &()) {}

        fn update(&mut self, (): (), _ctx: &mut Context<Self>) -> Update {
            Update::none()
        }

        fn view(&self, _ctx: &Context<Self>) -> Element {
            VStack::new()
                .child(
                    Text::new("under").style(
                        Style::new()
                            .underline()
                            .underline_color(Color::Rgb(255, 64, 64)),
                    ),
                )
                .child(Text::new("strike").style(Style::new().strikethrough()))
                .into()
        }
    }

    #[test]
    fn underline_shape_color_and_strikethrough_convert_to_decorations() {
        let mut fonts = test_fonts();
        let metrics = fonts.metrics();
        let host_cell = HostPixelSize {
            width: metrics.cell.width,
            height: metrics.cell.height,
        };
        let mut hosted = HostedApp::new(
            App::new(),
            StyledApp,
            (),
            controlled_profile(16, 3, host_cell),
            (),
        )
        .expect("hosted app");
        let size = PixelSize {
            width: 16 * metrics.cell.width,
            height: 3 * metrics.cell.height,
        };
        let mut scene = FrameScene::new(Palette::default());
        assert_eq!(hosted.advance().expect("advance"), Wait::Now);
        let frame = hosted.frame().expect("frame").expect("frame");
        scene.update(&mut fonts, &frame, size);
        let rows = &scene.scene().expect("scene").surfaces[0].rows;
        assert_eq!(
            rows[0].decorations,
            vec![Decoration {
                kind: DecorationKind::Underline,
                columns: 0..5,
                color: Rgba([255, 64, 64, 255]),
            }]
        );
        assert_eq!(rows[1].decorations.len(), 1);
        assert_eq!(rows[1].decorations[0].kind, DecorationKind::Strikethrough);
        assert_eq!(rows[1].decorations[0].columns, 0..6);
    }

    /// A PNG of `width` by `height` pixels of one color.
    fn png(width: u32, height: u32, rgba: [u8; 4]) -> std::sync::Arc<[u8]> {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, width, height);
        encoder.set_color(png::ColorType::Rgba);
        let mut writer = encoder.write_header().expect("header");
        writer
            .write_image_data(&rgba.repeat((width * height) as usize))
            .expect("pixels");
        writer.finish().expect("png");
        bytes.into()
    }

    struct PictureApp(std::sync::Arc<[u8]>);

    impl Component for PictureApp {
        type Message = ();
        type Properties = ();
        type State = u32;

        fn create_state(&self, (): &()) -> u32 {
            0
        }

        fn update(&mut self, (): (), _ctx: &mut Context<Self>) -> Update {
            Update::none()
        }

        fn on_key(&mut self, _key: KeyEvent, ctx: &mut Context<Self>) -> KeyUpdate {
            ctx.state += 1;
            KeyUpdate::handled(Update::render())
        }

        fn view(&self, ctx: &Context<Self>) -> Element {
            let picture = VStack::new()
                .child(Text::new(format!("Count: {}", ctx.state)))
                .child(tui_lipan::prelude::Image::from_bytes(
                    std::sync::Arc::clone(&self.0),
                ));
            // Dims the picture's top row of cells.
            let dimmed = VStack::new()
                .child(Spacer::new().height(Length::Px(1)))
                .child(
                    Canvas::new()
                        .style(Style::new().dim_by(0.5))
                        .height(Length::Px(1)),
                );
            ZStack::new().child(picture).child(dimmed).into()
        }
    }

    /// A frame whose images did not change keeps those of the scene, pixels, recolors and all.
    #[test]
    fn images_stay_while_only_cells_change() {
        let mut fonts = test_fonts();
        let metrics = fonts.metrics();
        let cell = HostPixelSize {
            width: metrics.cell.width,
            height: metrics.cell.height,
        };
        let app = PictureApp(png(20, 30, [200, 100, 50, 255]));
        let profile = controlled_profile(12, 4, cell);
        let mut hosted = HostedApp::new(App::new(), app, (), profile, ()).expect("hosted app");
        let size = PixelSize {
            width: 12 * metrics.cell.width,
            height: 4 * metrics.cell.height,
        };
        let mut scene = FrameScene::new(Palette::default());
        let mut show = |hosted: &mut HostedApp<PictureApp>| {
            assert_eq!(hosted.advance().expect("advance"), Wait::Now);
            let frame = hosted.frame().expect("frame").expect("a frame");
            scene.update(&mut fonts, &frame, size);
            let generation = frame.generation;
            let changed = frame.surfaces[0].images_changed;
            hosted.presented(generation, PresentOutcome::Presented);
            scene.submitted();
            let shown = scene.scene().expect("scene");
            let image = shown.images.first().expect("an image").clone();
            let placed = shown.surfaces[0].images.clone();
            let recolors = shown.recolors.clone();
            (changed, image, placed, recolors)
        };
        let (changed, first, placed, recolors) = show(&mut hosted);
        assert!(changed);
        assert_eq!(placed.len(), 1);
        let pixels = first.source.pixels().expect("pixels");
        assert_eq!(&pixels.data[..4], [200, 100, 50, 255]);
        let [dimmed] = &placed[0].recolored[..] else {
            panic!("one row of cells dims it: {:?}", placed[0].recolored);
        };
        let row = metrics.cell.height;
        let top_row = PixelRect {
            origin: PixelOffset {
                x: 0,
                y: i32::try_from(row).expect("a cell's height"),
            },
            size: PixelSize {
                width: 20,
                height: row,
            },
        };
        assert_eq!(dimmed.area, top_row);
        let [recolor] = &recolors[..] else {
            panic!("one recolor: {recolors:?}");
        };
        assert_eq!(recolor.id, dimmed.recolor);
        let RecolorTable::Channels(channels) = recolor.source.table() else {
            panic!("dimming works channel by channel");
        };
        assert_eq!(channels[0][200], 100);

        hosted.advance_clock(Duration::from_millis(50));
        hosted.dispatch(HostEvent::Key(KeyEvent::new(
            KeyCode::Char('+'),
            KeyMods::NONE,
        )));
        let (changed, next, kept, kept_recolors) = show(&mut hosted);
        assert!(!changed);
        assert_eq!(kept, placed);
        assert!(Rc::ptr_eq(&kept_recolors[0].source, &recolor.source));
        assert!(Rc::ptr_eq(&next.source, &first.source));
        assert_eq!((next.id, next.revision), (first.id, first.revision));
    }

    struct OpacityCellsApp;

    const ACCENT: Color = Color::Rgb(20, 140, 130);
    const PANEL: Color = Color::Rgb(28, 36, 46);

    impl Component for OpacityCellsApp {
        type Message = ();
        type Properties = ();
        type State = ();

        fn create_state(&self, (): &()) {}

        fn update(&mut self, (): (), _ctx: &mut Context<Self>) -> Update {
            Update::none()
        }

        fn view(&self, _ctx: &Context<Self>) -> Element {
            let span = |text: &str, style: Style| Text::new(text).style(style);
            VStack::new()
                .child(Text::new("default"))
                .child(span(
                    "button",
                    Style::new().fg(Color::Rgb(240, 244, 248)).bg(ACCENT),
                ))
                .child(span("panel", Style::new().bg(PANEL)))
                .child(span(
                    "reverse",
                    Style::new()
                        .fg(Color::Rgb(220, 220, 220))
                        .bg(ACCENT)
                        .reverse(),
                ))
                .child(
                    HStack::new()
                        // A cap in the accent, a half block in the panel color and one in the
                        // window background over the accent, then text in the panel color.
                        .child(span("\u{e0b6}", Style::new().fg(ACCENT)))
                        .child(span("\u{2580}", Style::new().fg(PANEL).bg(ACCENT)))
                        .child(span(
                            "\u{2584}",
                            Style::new().fg(Color::Rgb(16, 24, 32)).bg(ACCENT),
                        ))
                        .child(span("p", Style::new().fg(PANEL))),
                )
                .into()
        }
    }

    #[test]
    fn translucent_cells_choose_background_and_fill_glyph_alpha() {
        let mut fonts = test_fonts();
        let metrics = fonts.metrics();
        let host_cell = HostPixelSize {
            width: metrics.cell.width,
            height: metrics.cell.height,
        };
        let frame_bg = [16, 24, 32];
        let mut hosted = HostedApp::new(
            App::new().background(Color::Rgb(frame_bg[0], frame_bg[1], frame_bg[2])),
            OpacityCellsApp,
            (),
            controlled_profile(16, 5, host_cell),
            (),
        )
        .expect("hosted app");
        let size = PixelSize {
            width: 16 * metrics.cell.width,
            height: 5 * metrics.cell.height,
        };
        let mut scene = FrameScene::new(Palette::default());
        assert!(scene.set_background_opacity(0.6));
        assert_eq!(hosted.advance().expect("advance"), Wait::Now);
        let frame = hosted.frame().expect("frame").expect("frame");

        // Alphas of: the default, button, panel and reverse rows' first background, then each
        // glyph of the last row, in column order.
        for (cells, backgrounds, glyphs) in [
            (
                TranslucentCells::WindowBackground,
                [153, 255, 255, 255],
                [255, 255, 153, 255],
            ),
            (
                TranslucentCells::Surfaces,
                [153, 255, 153, 255],
                [255, 153, 153, 255],
            ),
            (
                TranslucentCells::All,
                [153, 153, 153, 255],
                [153, 153, 153, 255],
            ),
        ] {
            scene.set_translucent_cells(cells);
            // A changed mode drops the retained scene, so every row converts again.
            assert!(scene.scene().is_none());
            scene.update(&mut fonts, &frame, size);
            assert_eq!(scene.last_converted_rows(), 5);
            let rows = &scene.scene().expect("scene").surfaces[0].rows;
            let got: Vec<u8> = rows[..4]
                .iter()
                .map(|row| row.backgrounds[0].color.0[3])
                .collect();
            assert_eq!(got, backgrounds, "{cells:?} backgrounds");
            let mut last: Vec<_> = (rows[4].glyphs.iter())
                .map(|glyph| (glyph.placed.column, glyph.color.0[3]))
                .collect();
            last.sort_unstable();
            let got: Vec<u8> = last.into_iter().map(|(_, alpha)| alpha).collect();
            assert_eq!(got, glyphs, "{cells:?} glyphs");
            assert!(rows[1].glyphs.iter().all(|glyph| glyph.color.0[3] == 255));
            scene.submitted();
        }
    }
}
