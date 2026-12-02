# Overlay surfaces

Design for Milestone 10, part 1: splitting overlay roots into separate presentation surfaces in
`tui-lipan` and compositing them in `tui-lipan-desktop`. Builds on
[presentation.md](presentation.md).

## Host surface limit

`HostProfile` gains `pub max_surfaces: usize`, defaulting to `1` in `HostProfile::new`.

- `max_surfaces <= 1` produces the single-surface frame (`SurfaceId::FRAME`), identical to today.
- `max_surfaces > 1` allows `tui-lipan` to promote up to `max_surfaces - 1` eligible overlay roots
  into separate surfaces above surface `0`, ordered back to front.
- The terminal frontend never uses `HostProfile` and always renders one surface; its output bytes
  are unchanged.
- `tui-lipan-desktop` sets `max_surfaces` to `16` for both live windows and offscreen renders.

## Which subtrees become surfaces

Only `NodeTree::overlay_roots()` are candidates in part 1 (pane surfaces belong to part 2).

Splitting obeys two rules:

1. **Merge first — nothing painted above a surface may read its cells.** An overlay merges into the
   layer below whenever anything in its paint depends on cells underneath it, unless that effect is
   a host-compositable property:
   - A non-empty `backdrop` other than a per-cell background `ColorTransform::Dim` or
     `ColorTransform::Tint` (solid fills, foreground transforms, `dim_by`, `tint`, or contrast
     overrides still merge).
   - A translucent surface background (`Paint::Alpha` with `alpha < 255`).
   - A custom visual effect whose `uses_backdrop()` returns `true` (e.g. `PortalReveal`).
   - `OverlayClearRestoreMode::PreserveBackgroundOnly` when any painted cell in the overlay's rect
     leaves `bg == Color::Reset` (which inherits the underlying cell's `bg` in one-surface mode).
   - `OverlayClearRestoreMode::PreserveForeground` when any non-clear cell leaves `fg` or `bg` as
     `Color::Reset` (or inherits underline color from below).
   - A descendant whose painted rect extends outside the overlay's `clear_rect`, or an ancestor
     `EffectScope` whose effect reads the backdrop.
   - Whole-frame post-overlay chrome active on the frame (DevTools extra root, drag previews,
     inspector highlight, active IME preedit, or active cursor trail).
2. **Contiguous top suffix preserves Z-order.** If overlay `k` merges, it reads everything below
   it, so overlays `0..=k` paint together with the base tree into surface `0`. Only the contiguous
   suffix `(last_merged + 1)..len` splits into separate surfaces. When more overlays qualify than
   `max_surfaces - 1`, the bottom-most excess merge into surface `0` so the topmost
   `max_surfaces - 1` overlays stay separate.

Under these rules:

- `command_palette`, opaque `Modal`s (with empty backdrop or with a `transform_bg(dim/tint)`
  backdrop), solid-bg `Popover`s, and solid-bg `Toast`s (including sliding and restacking toasts)
  split into their own surfaces.
- `modal_animation` uses `PortalReveal` (`uses_backdrop() == true`), so it stays merged into
  surface `0` across enter, settled open, and exit (checked via
  `VisibilityAnimation::uses_backdrop_effect()` so settling never flips `1 <-> 2` surfaces). With
  `PortalReveal` removed, its `transform_bg(dim(0.35))` backdrop composites on the host via
  `Surface.backdrop`.

### Compositable backdrop transforms

When an overlay's `backdrop` style sets only `bg_transform` to `ColorTransform::Dim` or
`ColorTransform::Tint`, `tui-lipan` emits `Surface.backdrop = Some(BackdropTransform::Dim(amount))`
or `Tint { color, amount }` (scaled by the overlay's animation visibility progress) and excludes
split overlays from `ImageScene` backdrop baking. The host applies active backdrop transforms in
back-to-front order to the frame background, lower surfaces' `BackgroundRun` colors, the
linear-corrected glyph background reference (`blend::background`), and lower surfaces'
`ImagePlacement`s (composing stacked split backdrops with any existing `Channels` or `Cube` GPU
recolor LUT), matching one-surface transforms with zero cell conversions during enter and exit.
`VisualEffect::Custom` with `uses_backdrop()` always merges because an arbitrary callback can
inspect any cell beneath it.

## Surface cells and transparency

Each split overlay paints into its own local grid sized to the overlay's layout rectangle `(w, h)`
in surface-local coordinates `(0..w, 0..h)`:

- `origin` is the overlay's painted top-left corner in physical frame pixels:
  `(base_rect.x - content_rect.x) * cell.width + round(fractional_offset.x * cell.width)` (and
  similarly for `y`). Sliding (`VisibilityAnimation::slide`) and restacking (`Animated` position
  transitions) move `origin` at 1-pixel sub-cell granularity without changing local cells, snapping
  back to exact cell alignment at rest.
- `clip` is the pixel-level intersection of the overlay's pixel rectangle with the viewport pixel
  rectangle, so entering and leaving edges clip smoothly by pixels.
- `opacity` carries the overlay's `VisibilityAnimation` content opacity (`0.0..=1.0`). When
  `0.0 < opacity < 1.0`, the desktop renderer draws the surface into an offscreen layer and
  composites it at `opacity` on the GPU without re-converting cells. Invisible zero-opacity
  overlays (`opacity <= EPSILON` with no custom effect) emit no surface and do not force overlays
  below them to merge.

**Transparency is separate from `Color::Reset`.** Default `Modal` and `CommandPalette` frames paint
`frame_style.bg = Color::Reset` (`OverlayClearRestoreMode::Opaque`), which means the opaque frame
background (`frame_bg`), not transparency. `CellRef::is_transparent(&self) -> bool` distinguishes
the two:

- On surface `0`, `is_transparent()` is always `false`; every cell paints, and `Color::Reset`
  resolves to `frame_bg`.
- On any surface `> 0`, unpainted cells outside the overlay's painted shape report
  `is_transparent() == true` and are skipped by the host (no background, glyph, decoration, or
  hyperlink). Painted cells — including `Color::Reset` on an opaque modal — report
  `is_transparent() == false`, so `Color::Reset` resolves to opaque `frame_bg` on every surface.

## Surface identity, damage, images, and cursor

- **Identity**: `SurfaceId::FRAME` (`0`) is always the base surface. Split overlays are keyed by
  `OverlayId` (managed overlays) or generational `NodeId` (declarative portals and popovers). A
  monotonic counter allocates ids starting at `1`; once a surface leaves the active split set, its
  `SurfaceId` is never reused within the host lifetime.
- **Per-surface damage**: `Presentation` retains one `RetainedSurface` (cells, extras, damage log,
  images, geometry) per active surface. When an overlay opens, closes, updates, or moves, surface
  `0` receives `Damage::Rows(&[])` (zero rows converted on the host). When a split overlay only
  changes `origin` (sliding or restacking with unchanged content), its local grid is unchanged and
  it also emits `Damage::Rows(&[])`. Unacknowledged (`NotPresented` / `Lost`) damage and surface
  set changes stay pending across frames until `PresentOutcome::Presented`.
- **Per-surface images**: Each surface records its own `ImageScene` in surface-local coordinates
  while sharing a single `ImageSourceKey` namespace across the frame. Images on surface `0` are not
  occluded by split overlays above them because the renderer draws surfaces back to front.
- **Cursor**: Painting records which surface placed the caret and its surface-local `(column, row)`,
  so `Cursor.surface` names the owning surface and the renderer draws it under any surfaces above
  it. IME `caret_area()` still reports frame-relative cell coordinates.

## Hit-testing and focus

Surfaces are purely a presentation split. `NodeTree`, `overlay_roots()`, pointer hit-testing,
pointer capture, focus trapping, focus restoration, and the semantic tree remain owned by
`tui-lipan` in frame cell coordinates, completely unaware of surface boundaries.

## Verification invariant

**At rest, flattening all surfaces back to front equals the one-surface (`max_surfaces = 1`) frame,
cell for cell** (symbol, width, `fg`, `bg`, underline color, modifiers, hyperlink, and cursor screen
position):

- Start with surface `0`'s grid.
- For each surface `> 0`, walk cells whose screen position falls inside `surface.clip` and whose
  `!cell.is_transparent()`, overwriting the flattened grid cell at `(origin_col + x, origin_row + y)`.
- Compare cell for cell against the same state rendered with `max_surfaces = 1`.

This invariant is tested across the gallery's overlay archetypes (command palette, opaque and
backdrop modals, popovers, solid and default toasts, stacked overlays, and surface limits), paired
with desktop offscreen pixel-equivalence and per-frame cell-conversion counts.

## Pixel-scrolling scroll views

On multi-surface hosts (`max_surfaces > 1`), trackpad `ScrollDelta::Pixels` remainders in
`ScrollView`, `List`, `DocumentView`, and `TextArea` move content by physical pixels and ease onto
the nearest cell boundary after input pauses (90 ms delay, 120 ms ease-out).

### Why a scroll view must be its own surface

A scroll view cannot use a clip on surface `0` for sub-cell pixel scrolling:

1. Each `Surface` carries one `origin: PixelPoint` and one `clip: PixelRect` for its whole
   `CellGrid`; cells stay on an integer grid ([presentation.md](presentation.md)).
2. Surface `0` (`SurfaceId::FRAME`) holds the surrounding chrome — borders, scrollbars, headers,
   sibling panels, and pinned gutters — anchored at `(0, 0)`. Moving surface `0`'s `origin` would
   shift the whole window, and narrowing its `clip` would hide everything outside the scroll view.
3. Promoting the active scroll viewport to its own surface above its owning layer (`0` when in the
   base tree, or right above its at-rest split overlay) with `clip` set to the inner viewport pixel
   rect and an overscanned local grid (1 extra row or column in the scroll direction, or the full
   previous item height for multi-line `List` items) shifts only the viewport content by physical
   pixels while leaving chrome stationary on surface `0`.
4. While the sub-cell offset moves within a cell (during continuous trackpad input or the settle
   ease-out), neither surface `0` nor the scroll surface changes cells (`Damage::Rows(&[])`), so
   **0 cells/frame** are converted on the host and the GPU repaints only `surface.clip`. Once
   settled, the scroll surface drops and the frame matches a single-surface cell scroll pixel for
   pixel, returning to `Wait::Idle`.
5. **Merge-first Z-order safety**: the scroll view stays merged into its owning surface whenever a
   merged overlay sits above it, its owning split overlay is moving or fading, an ancestor
   `EffectScope` blocks splitting, or any later-painted node in the same root overlaps its viewport
   (such as a later `ZStack` sibling). On horizontal pixel scroll in `DocumentView` and `TextArea`,
   any line-number gutter stays pinned on surface `0`; diagonal input with a gutter locks to the
   dominant axis so line numbers stay aligned with text rows.
6. The terminal frontend (`max_surfaces == 1`) never promotes a scroll surface and keeps row-step
   scrolling unchanged.

## Animating terminal panes

An `Animated` subtree containing a `Terminal` pane (using `position_transition(true)` and/or
`size_transition(true)`) promotes to its own presentation surface above surface `0` (and below split
overlays) while motion is in flight:

- **No double-paint on surface `0`**: promoted animating panes are skipped when painting surface
  `0`, so surface `0` shows the background or settled panes underneath without ghosts at the
  destination and emits `Damage::Rows(&[])` while panes glide.
- **Physical-pixel `origin` and `clip`**: each animating pane paints once into a local grid sized
  to `max(start_size, target_size)` (so shrinking panes keep their content intact without
  re-laying out mid-motion). Every animation tick updates only `origin` (1-pixel sub-cell glide)
  and `clip` (1-pixel visual width/height), yielding **0 cells/frame** converted on both surface
  `0` and the moving panes while keeping adjacent resizing panes flush to the exact pixel.
- **Deferred PTY resize**: while any ancestor `Animated` is animating position or size,
  `Terminal` holds back `on_resize` and keeps its pre-motion PTY size. As soon as motion finishes,
  `Terminal::on_resize` fires once with the settled `(cols, rows)` and the pane merges back into
  surface `0`. Pure moves never resize the PTY.
- **Live output, images, and cursor**: live PTY output arriving mid-motion routes through the full
  surface paint so only the pane's changed rows update; Kitty images and the focused caret ride on
  the pane's own surface in surface-local coordinates.
- **Merge-first Z-order safety**: panes promote only when no merged overlay sits above surface `0`,
  no ancestor `EffectScope` or custom/color animation blocks splitting, and no later non-promoted
  sibling overlaps the pane's visual bounds.
- Demonstrated end to end by tui-lipan's `animated_panes` gallery example.

## Zero-repaint surface motion and occluded-surface culling

- **Skip cell repaint on pure motion frames (`tui-lipan`)**: `DirtyLevel::SurfaceMotionOnly` and
  `Screen::draw_surface_motion` update existing split surfaces' `origin`, `clip`, `opacity`, and
  `backdrop` directly on `Presentation` without repainting ratatui cell buffers or diffing cells.
  It runs only on `HostScreen` (`max_surfaces > 1`) when every animating/scrolling node is already
  backed by an active split surface, no live terminal or text output changed, scroll overscan
  directions are unchanged, and no surface cursor crosses its clip boundary; any other condition
  falls back to a normal paint. `TerminalScreen` always returns `Ok(false)`.
- **Cached local row bounds and opaque occlusion (`crates/render`)**: `damage::Tracker` caches
  surface-local unclipped row bounds and `covers_glyphs` flags per surface so pure
  `origin`/`clip`/`opacity`/`backdrop` changes translate in O(rows) without re-measuring glyphs.
  `paint` computes a conservative opaque cover rectangle for each `opacity >= 1.0` surface whose
  visible rows have gap-free alpha-255 backgrounds and subtracts higher covers from lower surfaces'
  draw areas, avoiding redundant lower-surface quad emission underneath opaque scrolling or
  animating surfaces.
