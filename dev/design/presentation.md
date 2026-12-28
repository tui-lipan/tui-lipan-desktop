# Presentation contract

tui-lipan owns the logical frame. The desktop host reads it through the
[host API](https://docs.tui-lipan.dev/hosting.html) and decides how to present it in pixels.

## Decisions

1. **Cells are canonical.** The framework can also supply native drawing commands and designate
   which grid glyphs they replace. The host shapes text, draws the display list over the grid
   and maps pointer positions through the measured clusters to the original input targets.
2. **A frame is a back-to-front list of surfaces**, not one buffer with layers on top. `render()`
   paints everything into one buffer in painter's order, so cells under an overlay are lost; a pane
   that slides needs the cells it uncovers.
3. **One surface is always valid.** A host states how many it can take. The terminal frontend takes
   one, so its frame is produced exactly as before, with no flattening step.
4. **The frame owns the image scene**, independent of any host graphics protocol.
5. **Cell size is one value per frame.** Per-pane zoom is out of scope; surfaces leave room for it.

## Shape

```rust
pub struct PresentationFrame<'a> {
    pub generation: u64,
    pub surfaces: &'a [Surface<'a>],      // back to front
    pub cursor: Option<Cursor>,
    pub background: Option<Color>,
}

pub struct Surface<'a> {
    pub id: SurfaceId,                    // stable while the surface lives
    pub origin: PixelPoint,               // cell-aligned unless animating
    pub clip: PixelRect,
    pub opacity: f32,
    pub cells: CellGrid<'a>,
    #[cfg(feature = "native-render")]
    pub primitives: &'a [NativePrimitive], // changes require full surface damage
    pub images: &'a [ImagePlacement],     // ordered by plane, then z
    pub damage: Damage<'a>,               // Full, or rows and column ranges
}

pub struct ImagePlacement {
    pub source: ImageSourceKey,           // plus a revision; pixels are fetched by key
    pub source_rect: PixelRect,
    pub dest: PixelRect,                  // surface-relative
    pub visible: RegionId,                // occlusion within the surface, resolved by tui-lipan
    pub plane: ImagePlane,                // BelowText or AboveText
    pub z: i32,
}
```

## Cells

`CellGrid` reads grapheme, width, foreground, background, underline color, style and transparency
(`is_transparent`), without allocating per cell. Transparency is separate from `Color::Reset`: on
surfaces above surface `0`, unpainted cells are transparent and skipped by the host, whereas
painted `Color::Reset` cells resolve to the opaque frame background on any surface. Underline shape,
underline color and hyperlinks travel with the cells. A metadata-only edit can damage a row.

Colors stay symbolic (`Reset`, ANSI, indexed, RGB). The host resolves them against the palette it
reported, so a palette change repaints without a layout.

## Surfaces

tui-lipan decides which subtrees become surfaces, up to the host's limit. A subtree may be separate
only when nothing painted above it reads its cells. Backdrop effects (dim, tint, blur-like
characters) and transparent backgrounds read what is below, so such an overlay either merges with
everything it reads, or the effect is expressed as a property the host can composite. Merge first;
add compositable properties one at a time, each pixel-checked against the merged result.

Splitting order: overlay roots, then panes that animate. A pane that animates keeps its PTY size
until the motion ends.

## Invariants

- Flattening all surfaces at rest equals the one-surface frame, cell for cell.
- Partial damage applied to the previous frame equals a full frame.
- A pixel layer never appears above a surface that covers it in cells.
- Presentation is acknowledged. Until the host reports success, image uploads, resource retirement
  and presentation tokens stay pending, as with the terminal host.
- Ids are never reused within a host lifetime.

## Image damage

Compare placements in draw order, including repeated placements and source revisions. A swap
can change the overlap even when both rectangles and all image bytes are unchanged. Redraw
both old and new visible areas when a placement changes.
