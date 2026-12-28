# Rendering

The frame contract is [dev/design/presentation.md](../../dev/design/presentation.md).

## Cells

- tui-lipan decides every cell: its grapheme, width, style and color. The renderer decides pixels.
- A wide grapheme covers exactly the cells tui-lipan gave it, whatever the font's advance is.
- Cells are opaque input. Never infer widgets, borders or panes from their content.

## Text

- Cell size comes from the primary font's metrics, rounded to whole physical pixels. Every cell
  edge lands on a pixel edge, at every scale factor.
- Box drawing, blocks, braille, legacy computing and powerline glyphs are drawn by us, not by the
  font, so they join across cells. `tui-lipan`'s `src/capture/png/boxdraw.rs` is prior art.
- Nerd Font icons and emoji are scaled into their cells, never clipped. An icon may also use the blank
  cell after it, never a non-blank one; whoever calls `Fonts::shape` passes that blank cell.
- For grid text, shape runs and place each cluster on its cells. Ligatures are off unless the user enables them.
- With `native-render`, shape each pixel line as a unit and retain its cluster positions for pointer
  dispatch. Suppress only the fallback glyphs identified by the framework.
- The atlas is bounded, evicts by least recent use, and can be dropped and rebuilt at any frame.
- Outlines are hinted vertically only, with skrifa's port of FreeType's light autohinter. swash's own
  hinting does not match Ghostty; never go through it for outlines.
  `accents` adds what FreeType >= 2.14 does to marks; check changes there against FreeType itself.
- Cell metrics and icon rules follow Ghostty's. `scripts/generate-icon-rules` rebuilds the rule table.
- Synthesize bold or italic only when no face exists.

## Composition

- Paint each surface in order from backgrounds through images below text, grid glyphs and
  decorations, native drawing commands, images above text and finally the cursor.
- Transparency is carried by `CellRef::is_transparent()`, separate from `Color::Reset`. On surfaces
  above surface `0`, transparent cells are skipped; painted `Color::Reset` cells resolve to
  `frame_bg` on any surface. Layered surfaces on translucent windows keep a separate mask for
  backgrounds that replace the destination, including zero-alpha backgrounds.
- Glass (`Surface::glass`, `BackgroundRun::glass`) mixes with the backgrounds below in sRGB, never
  with their text, images or shadows. `glass.rs` works its colors out from the scene, not from drawn
  pixels, so what is below may be culled. Design:
  [dev/design/surfaces.md](../../dev/design/surfaces.md).
- Pixel content obeys clips and occlusion from the frame. Nothing drawn in pixels may cover a
  surface above it.
- Blend in one documented color space. Match Ghostty's default unless a comparison says otherwise.
- Animation timing comes from tui-lipan's clock through the frame, never from the renderer.

## Damage

- Redraw only on new damage, resize, scale change or expose. No continuous redraw.
- Partial and full redraws of the same frame are pixel-identical.

## Images

- Image bytes arrive decoded by tui-lipan, behind an `ImageSource` the scene keeps while the image
  shows. Textures are made per id and revision, and read their pixels only then, or after a loss.
- Damage comes from comparing placements and revisions with what was drawn, never from the frame.
- Texels are premultiplied in linear light before any filtering, in the shader: transparent texels
  lend no color, and nothing outside the source rectangle bleeds in. Minified images average the
  pixel's footprint on a mip level (box filter); magnified ones are bilinear.
- Recolors (backdrops, effect scopes over images) come from tui-lipan as tables, not pixels.
  `recolors.rs` lays every table the scene applies out in one `Rgba8Uint` texture, 256 colors a
  row (WebGL2 limits allow no storage buffers); image quads are split by recolor area and carry
  the table's row and kind. The shader recolors each texel before filtering; on a mip level that is
  the texel average, not exact past halving.
- Memory is bounded in `textures.rs`: shown images are never evicted, hidden ones go by last use
  past the budget, and one image over its limit is scaled down on the CPU. `docs/graphics.md`
  states the limits.
