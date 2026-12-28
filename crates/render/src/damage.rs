//! Which pixels a scene changes, given the scene before it.
//!
//! Damage arrives as rows, but a row's ink reaches outside its cells, so what is tracked is the area
//! each row actually drew. The damaged pixels are where it drew before and where it draws now.
//! Images carry no damage: a placement that differs, or whose image has a new revision, damages
//! where it shows, before and now.

use std::collections::HashMap;

use tui_lipan_desktop_text::{CellMetrics, PixelOffset, PixelSize};

use crate::{
    area::Area,
    layout::{self, Extent},
    scene::{
        BackdropKey, BackdropTransform, Cursor, Damage, Glyph, ImageId, ImagePlacement, Rgba, Row,
        Scene, ShadowKey, Surface, SurfaceId, SurfaceShadow,
    },
};

/// Past this many separate areas, one that covers them all is cheaper.
const MAX_AREAS: usize = 16;

/// Areas to redraw. They never overlap, so nothing is blended twice.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Region {
    areas: Vec<Area>,
}

impl Region {
    pub(crate) fn areas(&self) -> &[Area] {
        &self.areas
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.areas.is_empty()
    }

    fn add(&mut self, mut area: Area) {
        if area.is_empty() {
            return;
        }
        // A merged area can reach others, so look again until it reaches none.
        while let Some(index) = self.areas.iter().position(|other| other.intersects(area)) {
            area = area.union(self.areas.swap_remove(index));
        }
        self.areas.push(area);
        if self.areas.len() > MAX_AREAS {
            let all = self.areas.drain(..).fold(Area::default(), Area::union);
            self.areas.push(all);
        }
    }

    fn intersects(&self, area: Area) -> bool {
        self.areas.iter().any(|other| other.intersects(area))
    }
}

/// What the retained target shows.
#[derive(Debug)]
pub(crate) struct Tracker {
    shown: Option<Shown>,
}

#[derive(Debug)]
struct Shown {
    size: PixelSize,
    metrics: CellMetrics,
    background: Rgba,
    surfaces: Vec<ShownSurface>,
    cursor: Option<(Cursor, Area)>,
}

#[derive(Debug)]
pub(crate) struct ShownSurface {
    id: SurfaceId,
    geometry: Geometry,
    /// What each row drew, in window pixels (clipped to window and surface clip).
    pub(crate) rows: Vec<Area>,
    /// Unclipped ink bounds of each row in surface-local pixels relative to `(0, 0)`, cached so
    /// pure `origin`/`clip`/`opacity`/`backdrop` changes translate in O(rows) without re-measuring
    /// every glyph.
    local_rows: Vec<Area>,
    /// Cached [`layout::covers_glyphs`] per row, computed only for rows above another surface.
    covers_glyphs: Vec<Option<bool>>,
    images: Vec<ShownImage>,
    primitives: Area,
    /// Window-clipped drop-shadow bounds drawn behind this surface (empty when unshadowed).
    shadow_area: Area,
}

/// A placement as drawn: with its image's revision, and where it shows in window pixels.
#[derive(Debug, PartialEq)]
struct ShownImage {
    placement: ImagePlacement,
    revision: Option<u64>,
    areas: Vec<Area>,
}

impl ShownImage {
    fn new(
        placement: &ImagePlacement,
        revision: Option<u64>,
        origin: PixelOffset,
        bounds: Area,
    ) -> Self {
        let dest = layout::shifted(placement.dest, origin);
        let areas = (placement.visible.iter())
            .map(|visible| {
                layout::shifted(*visible, origin)
                    .intersect(dest)
                    .intersect(bounds)
            })
            .filter(|area| !area.is_empty())
            .collect();
        Self {
            placement: placement.clone(),
            revision,
            areas,
        }
    }
}

fn backdrop_key(backdrop: Option<BackdropTransform>) -> Option<BackdropKey> {
    backdrop.map(BackdropTransform::key)
}

fn shadow_key(shadow: Option<SurfaceShadow>) -> Option<ShadowKey> {
    shadow.map(SurfaceShadow::key)
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Geometry {
    origin: PixelOffset,
    clip: Area,
    opacity: f32,
    backdrop: Option<BackdropKey>,
    backdrop_text: bool,
    corner_radius: u32,
    shadow: Option<ShadowKey>,
    shadow_clip: Option<Area>,
    chrome_box: Option<Area>,
    columns: u16,
    rows: usize,
}

impl Geometry {
    fn of(surface: &Surface) -> Self {
        Self {
            origin: layout::origin(surface),
            clip: surface.clip.into(),
            opacity: layout::opacity(surface),
            backdrop: backdrop_key(surface.backdrop),
            backdrop_text: surface.backdrop_text,
            corner_radius: layout::corner_radius(surface).to_bits(),
            shadow: shadow_key(surface.shadow),
            shadow_clip: surface.shadow_clip.map(Area::from),
            chrome_box: surface.chrome_box.map(Area::from),
            columns: surface.columns,
            rows: surface.rows.len(),
        }
    }
}

impl Tracker {
    pub(crate) fn new() -> Self {
        Self { shown: None }
    }

    /// Forgets what is shown: the next scene is drawn in full.
    pub(crate) fn reset(&mut self) {
        self.shown = None;
    }

    /// The areas the rows of each surface drew, in scene order.
    pub(crate) fn surfaces(&self) -> &[ShownSurface] {
        self.shown.as_ref().map_or(&[], |shown| &shown.surfaces)
    }

    /// Takes `scene` as shown and returns what must be redrawn for that to be true.
    pub(crate) fn advance(
        &mut self,
        scene: &Scene,
        extent: &mut dyn FnMut(&Glyph) -> Option<Extent>,
    ) -> Region {
        let window = Area::of_size(scene.size);
        let previous = self.shown.take().filter(|shown| {
            shown.size == scene.size
                && shown.metrics == scene.metrics
                && shown.background == scene.background
                && same_stacking(&shown.surfaces, &scene.surfaces)
        });
        let full = previous.is_none();
        let (mut old_surfaces, old_cursor) = previous
            .map(|shown| (shown.surfaces, shown.cursor))
            .unwrap_or_default();
        let backdrop_changed = !full && !same_backdrops(&old_surfaces, &scene.surfaces);

        let revisions: HashMap<ImageId, u64> = (scene.images.iter())
            .map(|image| (image.id, image.revision))
            .collect();
        let mut region = Region::default();
        let seen = Seen {
            window,
            metrics: &scene.metrics,
            revisions: &revisions,
        };
        let mut surfaces = if old_surfaces.len() == scene.surfaces.len()
            && old_surfaces
                .iter()
                .zip(&scene.surfaces)
                .all(|(old, surface)| old.id == surface.id && old.geometry == Geometry::of(surface))
        {
            for (old, surface) in old_surfaces.iter_mut().zip(&scene.surfaces) {
                seen.update_same_geometry(&mut region, surface, old, extent);
            }
            old_surfaces
        } else {
            let mut surfaces = Vec::with_capacity(scene.surfaces.len());
            for surface in &scene.surfaces {
                let old = old_surfaces
                    .iter()
                    .position(|old| old.id == surface.id)
                    .map(|index| old_surfaces.swap_remove(index));
                surfaces.push(seen.surface(&mut region, surface, old, extent));
            }
            for area in old_surfaces.into_iter().flat_map(ShownSurface::areas) {
                region.add(area);
            }
            surfaces
        };

        let cursor = scene.cursor.clone().and_then(|cursor| {
            let surface = scene.surfaces.iter().find(|s| s.id == cursor.surface)?;
            let area = layout::cells(
                surface,
                usize::from(cursor.row),
                &cursor.columns,
                &scene.metrics,
            );
            let area = area.intersect(window).intersect(surface.clip.into());
            Some((cursor, area))
        });
        if cursor != old_cursor {
            for (_, area) in old_cursor.iter().chain(&cursor) {
                region.add(*area);
            }
        }

        if full || backdrop_changed {
            region = Region::default();
            region.add(window);
        } else {
            add_text_over_changes(&mut region, scene, &mut surfaces);
        }
        self.shown = Some(Shown {
            size: scene.size,
            metrics: scene.metrics,
            background: scene.background,
            surfaces,
            cursor,
        });
        region
    }
}

/// Text on a cell without an opaque background is blended for whatever background is below (see
/// [`crate::blend`]), so it changes with it, including the ink outside the changed cells.
fn add_text_over_changes(region: &mut Region, scene: &Scene, surfaces: &mut [ShownSurface]) {
    if region.is_empty() {
        return;
    }
    let mut affected = Vec::new();
    for (surface, shown) in scene.surfaces.iter().zip(surfaces).skip(1) {
        for (index, ((&ink, covered), row)) in shown
            .rows
            .iter()
            .zip(&mut shown.covers_glyphs)
            .zip(&surface.rows)
            .enumerate()
        {
            if *covered.get_or_insert_with(|| layout::covers_glyphs(row)) {
                continue;
            }
            let cells = layout::cells(surface, index, &(0..surface.columns), &scene.metrics);
            if region.intersects(cells.intersect(shown.geometry.clip)) {
                affected.push(ink);
            }
        }
    }
    for area in affected {
        region.add(area);
    }
}

/// What every surface of a scene is seen with.
struct Seen<'a> {
    window: Area,
    metrics: &'a CellMetrics,
    revisions: &'a HashMap<ImageId, u64>,
}

impl Seen<'_> {
    /// Takes `surface` as shown, where it was `old`, and adds what that redraws to `region`.
    fn surface(
        &self,
        region: &mut Region,
        surface: &Surface,
        old: Option<ShownSurface>,
        extent: &mut dyn FnMut(&Glyph) -> Option<Extent>,
    ) -> ShownSurface {
        let geometry = Geometry::of(surface);
        let bounds = self.window.intersect(geometry.clip);
        let old = match old {
            Some(mut old) if old.geometry == geometry => {
                self.update_same_geometry(region, surface, &mut old, extent);
                return old;
            }
            old => old,
        };
        let images: Vec<_> = surface
            .images
            .iter()
            .map(|p| ShownImage::new(p, self.revision(p), geometry.origin, bounds))
            .collect();
        let shadow_area = layout::shadow(surface, self.metrics, self.window)
            .map_or(Area::default(), |shadow| shadow.area);
        let mut measure_local =
            |index: usize, row: &Row| layout::row_area_local(index, row, self.metrics, extent);
        let clip_local = |local: Area| local.translate(geometry.origin).intersect(bounds);
        let primitives = primitive_area(surface, bounds);
        region.add(primitives);
        let (rows, local_rows, covers_glyphs) = match old {
            Some(old)
                if old.geometry.columns == geometry.columns
                    && old.geometry.rows == geometry.rows
                    && !matches!(surface.damage, Damage::Full) =>
            {
                let mut local_rows = old.local_rows;
                let mut covers_glyphs = old.covers_glyphs;
                if let Damage::Rows(changed) = &surface.damage {
                    for &row_idx in changed {
                        let index = usize::from(row_idx);
                        if let (Some(local), Some(covered), Some(row)) = (
                            local_rows.get_mut(index),
                            covers_glyphs.get_mut(index),
                            surface.rows.get(index),
                        ) {
                            *local = measure_local(index, row);
                            *covered = None;
                        }
                    }
                }
                let rows: Vec<Area> = local_rows.iter().copied().map(clip_local).collect();
                let gone_images = old.images.into_iter().flat_map(|image| image.areas);
                let shown_images = images.iter().flat_map(|image| image.areas.iter().copied());
                old.rows
                    .into_iter()
                    .chain(gone_images)
                    .chain([old.shadow_area, old.primitives])
                    .chain(rows.iter().copied())
                    .chain(shown_images)
                    .chain(std::iter::once(shadow_area))
                    .for_each(|area| region.add(area));
                (rows, local_rows, covers_glyphs)
            }
            old => {
                let mut local_rows = Vec::with_capacity(surface.rows.len());
                let mut rows = Vec::with_capacity(surface.rows.len());
                let covers_glyphs = vec![None; surface.rows.len()];
                for (index, row) in surface.rows.iter().enumerate() {
                    let local = measure_local(index, row);
                    rows.push(clip_local(local));
                    local_rows.push(local);
                }
                let gone = old.into_iter().flat_map(ShownSurface::areas);
                let shown = images.iter().flat_map(|image| image.areas.iter().copied());
                gone.chain(rows.iter().copied())
                    .chain(shown)
                    .chain(std::iter::once(shadow_area))
                    .for_each(|area| region.add(area));
                (rows, local_rows, covers_glyphs)
            }
        };
        ShownSurface {
            id: surface.id,
            geometry,
            rows,
            local_rows,
            covers_glyphs,
            images,
            primitives,
            shadow_area,
        }
    }

    fn revision(&self, placement: &ImagePlacement) -> Option<u64> {
        self.revisions.get(&placement.image).copied()
    }

    /// Placements blend in order, and the same placement may be drawn more than once.
    /// Keep the common prefix and suffix so insertions do not redraw a stationary stack.
    fn update_images(
        &self,
        region: &mut Region,
        old: &mut Vec<ShownImage>,
        new: &[ImagePlacement],
        origin: PixelOffset,
        bounds: Area,
    ) {
        let mut damage = |image: &ShownImage| {
            for &area in &image.areas {
                region.add(area);
            }
        };
        if old.len() == new.len() {
            for (shown, p) in old.iter_mut().zip(new) {
                let revision = self.revision(p);
                if shown.placement != *p || shown.revision != revision {
                    damage(shown);
                    *shown = ShownImage::new(p, revision, origin, bounds);
                    damage(shown);
                }
            }
            return;
        }
        let same = |(shown, p): &(&ShownImage, &ImagePlacement)| {
            shown.placement == **p && shown.revision == self.revision(p)
        };
        let start = old.iter().zip(new).take_while(same).count();
        let kept = old[start..]
            .iter()
            .rev()
            .zip(new[start..].iter().rev())
            .take_while(same)
            .count();
        let end = old.len() - kept;
        for image in &old[start..end] {
            damage(image);
        }
        let changed = new[start..new.len() - kept].iter().map(|p| {
            let image = ShownImage::new(p, self.revision(p), origin, bounds);
            damage(&image);
            image
        });
        old.splice(start..end, changed);
    }

    fn update_same_geometry(
        &self,
        region: &mut Region,
        surface: &Surface,
        old: &mut ShownSurface,
        extent: &mut dyn FnMut(&Glyph) -> Option<Extent>,
    ) {
        let origin = old.geometry.origin;
        let bounds = self.window.intersect(old.geometry.clip);
        self.update_images(region, &mut old.images, &surface.images, origin, bounds);
        // Lifted labels reference row glyphs but extend beyond their row's
        // remaining ink. Repaint the gap even if the row is otherwise empty.
        if let Damage::Rows(changes) = &surface.damage {
            for op in &surface.primitives {
                if let crate::scene::PrimitiveInk::Label(label) = &op.ink
                    && changes.contains(&label.row)
                {
                    region.add(layout::shifted(op.clip, origin).intersect(bounds));
                }
            }
        }
        if surface.damage == Damage::Full {
            region.add(old.primitives);
            old.primitives = primitive_area(surface, bounds);
            region.add(old.primitives);
        }
        let ShownSurface {
            rows,
            local_rows,
            covers_glyphs,
            ..
        } = old;
        let mut redraw = |index: usize| {
            if let (Some(area), Some(local), Some(covered), Some(row)) = (
                rows.get_mut(index),
                local_rows.get_mut(index),
                covers_glyphs.get_mut(index),
                surface.rows.get(index),
            ) {
                region.add(*area);
                *local = layout::row_area_local(index, row, self.metrics, extent);
                *covered = None;
                *area = local.translate(origin).intersect(bounds);
                region.add(*area);
            }
        };
        match &surface.damage {
            Damage::None => {}
            Damage::Rows(changed) => {
                for row in changed {
                    redraw(usize::from(*row));
                }
            }
            Damage::Full => {
                for row in 0..surface.rows.len() {
                    redraw(row);
                }
            }
        }
    }
}

impl ShownSurface {
    /// Everything the surface drew.
    fn areas(self) -> impl Iterator<Item = Area> {
        let images = self.images.into_iter().flat_map(|image| image.areas);
        self.rows
            .into_iter()
            .chain(images)
            .chain([self.shadow_area, self.primitives])
    }
}

fn primitive_area(surface: &Surface, bounds: Area) -> Area {
    let origin = layout::origin(surface);
    surface
        .primitives
        .iter()
        .map(|command| layout::shifted(command.clip, origin).intersect(bounds))
        .fold(Area::default(), Area::union)
}

fn same_stacking(old: &[ShownSurface], new: &[Surface]) -> bool {
    if old.iter().map(|s| s.id).eq(new.iter().map(|s| s.id)) {
        return true;
    }
    let kept = |id: &SurfaceId| new.iter().any(|surface| surface.id == *id);
    let known = |id: &SurfaceId| old.iter().any(|surface| surface.id == *id);
    old.iter()
        .map(|surface| surface.id)
        .filter(kept)
        .eq(new.iter().map(|surface| surface.id).filter(known))
}

fn same_backdrops(old: &[ShownSurface], new: &[Surface]) -> bool {
    let old_backdrops = old.iter().filter_map(|surface| {
        Some((
            surface.id,
            surface.geometry.backdrop?,
            surface.geometry.backdrop_text,
        ))
    });
    let new_backdrops = new.iter().filter_map(|surface| {
        Some((
            surface.id,
            backdrop_key(surface.backdrop)?,
            surface.backdrop_text,
        ))
    });
    old_backdrops.eq(new_backdrops)
}

#[cfg(test)]
mod tests {
    use std::ops::Range;

    use super::*;
    use crate::scene::{
        BackgroundRun, CursorShape, Image, ImagePixels, ImagePlane, ImageSource, PixelPoint,
    };

    const COLOR: Rgba = Rgba([1, 2, 3, 255]);

    /// Pixels a damage test never reads.
    struct Unread;

    impl ImageSource for Unread {
        fn pixels(&self) -> Option<ImagePixels<'_>> {
            None
        }
    }

    fn row(columns: Range<u16>) -> Row {
        Row {
            backgrounds: vec![BackgroundRun {
                columns,
                color: COLOR,
                glass: None,
            }],
            ..Row::default()
        }
    }

    fn area(left: i32, top: i32, right: i32, bottom: i32) -> Area {
        Area {
            left,
            top,
            right,
            bottom,
        }
    }

    /// A partial redraw that covers too much still looks right, so the areas are checked here.
    #[test]
    fn only_what_changed_is_redrawn() {
        let size = PixelSize {
            width: 100,
            height: 100,
        };
        let cursor = |column| {
            Some(Cursor {
                surface: SurfaceId(1),
                row: 4,
                columns: column..column + 1,
                shape: CursorShape::Bar,
                color: COLOR,
            })
        };
        let mut scene = Scene {
            size,
            metrics: CellMetrics {
                cell: PixelSize {
                    width: 10,
                    height: 20,
                },
                baseline: 15,
                underline_position: 17,
                underline_thickness: 1,
                strikethrough_position: 10,
                strikethrough_thickness: 1,
                box_thickness: 1,
            },
            background: COLOR,
            surfaces: vec![Surface {
                id: SurfaceId(1),
                origin: PixelPoint::default(),
                clip: tui_lipan_desktop_text::PixelRect {
                    origin: PixelOffset::default(),
                    size,
                },
                opacity: 1.0,
                backdrop: None,
                backdrop_text: false,
                corner_radius: 0.0,
                shadow: None,
                shadow_clip: None,
                chrome_box: None,
                columns: 10,
                rows: vec![row(0..10); 5],
                primitives: Vec::new(),
                images: Vec::new(),
                damage: Damage::None,
            }],
            cursor: cursor(2),
            images: Vec::new(),
            recolors: Vec::new(),
        };
        let mut tracker = Tracker::new();
        let full = tracker.advance(&scene, &mut |_| None);
        assert_eq!(full.areas(), [area(0, 0, 100, 100)]);

        assert!(tracker.advance(&scene, &mut |_| None).is_empty());

        scene.surfaces[0].rows[1] = row(0..3);
        scene.surfaces[0].damage = Damage::Rows(vec![1]);
        scene.cursor = cursor(7);
        let region = tracker.advance(&scene, &mut |_| None);
        let expected = [
            area(0, 20, 100, 40),
            area(20, 80, 30, 100),
            area(70, 80, 80, 100),
        ];
        assert_eq!(region.areas(), expected);

        // An image damages where it shows, and only when it or its pixels change.
        let rect = |x, y, width, height| tui_lipan_desktop_text::PixelRect {
            origin: PixelOffset { x, y },
            size: PixelSize { width, height },
        };
        scene.surfaces[0].damage = Damage::None;
        scene.images = vec![Image {
            id: ImageId(7),
            revision: 0,
            source: std::rc::Rc::new(Unread),
        }];
        scene.surfaces[0].images = vec![ImagePlacement {
            image: ImageId(7),
            source: rect(0, 0, 4, 4),
            dest: rect(10, 10, 40, 40),
            visible: vec![rect(10, 10, 40, 20)],
            plane: ImagePlane::BelowText,
            recolored: Vec::new(),
        }];
        let shown = [area(10, 10, 50, 30)];
        assert_eq!(tracker.advance(&scene, &mut |_| None).areas(), shown);
        assert!(tracker.advance(&scene, &mut |_| None).is_empty());
        scene.images[0].revision = 1;
        assert_eq!(tracker.advance(&scene, &mut |_| None).areas(), shown);
    }

    #[test]
    fn origin_shift_reuses_local_row_areas_without_remeasuring_glyphs() {
        let size = PixelSize {
            width: 100,
            height: 100,
        };
        let mut scene = Scene {
            size,
            metrics: CellMetrics {
                cell: PixelSize {
                    width: 10,
                    height: 20,
                },
                baseline: 15,
                underline_position: 17,
                underline_thickness: 1,
                strikethrough_position: 10,
                strikethrough_thickness: 1,
                box_thickness: 1,
            },
            background: COLOR,
            surfaces: vec![Surface {
                id: SurfaceId(1),
                origin: PixelPoint { x: 0.0, y: 0.0 },
                clip: tui_lipan_desktop_text::PixelRect {
                    origin: PixelOffset { x: 0, y: 20 },
                    size: PixelSize {
                        width: 100,
                        height: 60,
                    },
                },
                opacity: 1.0,
                backdrop: None,
                backdrop_text: false,
                corner_radius: 0.0,
                shadow: None,
                shadow_clip: None,
                chrome_box: None,
                columns: 10,
                rows: vec![row(0..10); 5],
                primitives: Vec::new(),
                images: Vec::new(),
                damage: Damage::None,
            }],
            cursor: None,
            images: Vec::new(),
            recolors: Vec::new(),
        };
        let mut tracker = Tracker::new();
        let _ = tracker.advance(&scene, &mut |_| None);

        // Shifting origin with Damage::None must translate cached local row areas without calling
        // extent, while still damaging the clipped old+new bounds.
        scene.surfaces[0].origin = PixelPoint { x: 0.0, y: -7.0 };
        let mut extent_calls = 0usize;
        let region = tracker.advance(&scene, &mut |_| {
            extent_calls += 1;
            None
        });
        assert_eq!(extent_calls, 0);
        assert_eq!(region.areas(), [area(0, 20, 100, 80)]);
    }
}
