# Presentation contract

How tui-lipan hands a frame to a host. The types belong to tui-lipan and are its own; ratatui stays
private. This is a design: names may change when it lands, the rules should not.

## Decisions

1. **Cells are canonical.** Layout, hit testing and widget painting stay in cells. Pixels are a
   presentation of them.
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
painted `Color::Reset` cells resolve to the opaque frame background on any surface. ratatui's cell
has one underline flag, so double, curly, dotted and dashed underlines are carried in a sparse side
table, as is anything else it cannot hold (hyperlink identity). The side table follows every
operation that moves or overwrites cells: scrolling, partial repaint, overlays and effects. A stale
entry is a bug of the same severity as a wrong cell.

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

## Reuse

`DesiredScene` already separates wanted placements from committed host state, which is the right
seam. Two things tie it to Kitty: it is staged in thread-locals, and its eligibility rules and region
limit exist for the protocol. The scene moves into the frame; those rules move to the terminal
presenter.

## Open

- Whether `CellGrid` borrows ratatui's buffer behind accessors or is a crate-owned buffer ratatui
  renders into. Decide by measuring conversion on a full 400x120 repaint.
- Which effects become compositable properties.
