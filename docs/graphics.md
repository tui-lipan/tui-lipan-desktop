# Graphics

The window draws everything an application paints on the GPU, at the display's physical pixels:
cells, all five underline styles with their own colors, strikethrough, cursors, overlays with their
opacity, and images.

## Native application panes

Enable the `native-render` Cargo feature on `tui-lipan-desktop` for pixel-sized borders and controls.
Text keeps its cell spacing by default in standalone windows, child windows and PNG captures.

Choose either option or both on `DesktopOptions::default()`. Both require native drawing.

| Window option | `OffscreenOptions` field | Effect |
| --- | --- | --- |
| `.with_native_text(true)` | `native_text` | Shape eligible labels and individual lines proportionally. |
| `.with_native_paragraphs(true)` | `native_paragraphs` | Shape and reflow `DocumentView` prose within its original rows. |

Use the paragraph option alone to read proportional prose while keeping controls on the grid.
Selection, inline code backgrounds and pointer input follow the shaped text, including
right-to-left runs. Lines that cannot fit or would cross a clip keep their original layout.

Compare four renderings of the same view in `captures/render_modes/` with
`cargo run -p tui-lipan-desktop --features native-render --example render_modes`.

`native-pane` includes `native-render` and adds support for embedded application panes.
To keep the host application's widgets on the grid, use
`DesktopOptions::default().with_native_rendering(false)` or set `OffscreenOptions::native_rendering`
to `false`. Embedded panes keep their own rendering. To switch the whole app to grid drawing at
runtime, including embedded panes, call `ctx.set_native_rendering(false)` in the root view.

Standard frame borders follow the panel corners. A header or footer interrupts its own edge,
and integrated scrollbars run along the stroke. When a label crosses an overlay edge, text and
lines behind it fade. A thin outline in the panel color protects letters over low-contrast
backgrounds and images. It stays for the rest of the overlay to avoid flicker during scrolling.
The application controls the label and border colors.

## Surfaces

Eligible overlays (command palettes, opaque modals including those with `dim_by` or `transform_bg`
dim or tint backdrops, popovers, and solid-background toasts) are composited as separate surfaces above the
base window up to the host's surface limit (16). Opening, updating, moving, fading, dimming/tinting
the backdrop, or closing a separate overlay leaves the cells underneath untouched; sliding or
restacking overlays move at physical-pixel granularity and opacity fades and backdrop `dim`/`tint`
transforms composite on the host without re-converting cells. Trackpad pixel scrolling in `ScrollView`, `List`, `DocumentView`, `TextArea`, and `Terminal`
scrollback likewise promotes the inner viewport to a clipped surface that moves by physical pixels
with zero cell conversions and settles smoothly onto the nearest cell boundary when input pauses
(keeping live terminal output updating and forwarding wheel events to mouse-tracking child programs
unless `Shift` is held). Moving or resizing terminal panes wrapped in `Animated`
(`position_transition` / `size_transition`) promote to their own surfaces above the base window so
panes glide and resize at physical-pixel granularity with zero cell conversions while keeping each
pane's PTY size fixed until the motion finishes. Overlays that opt in via tui-lipan's
`OverlayChrome` (per widget or via `Theme::overlay_chrome`) are drawn with analytical rounded-corner
clips and soft drop shadows; overlays without it stay square and unshadowed. An overlay with a
translucent background, such as a toast on `Style::bg_alpha`, mixes with the backgrounds below it
and hides their text, as in a terminal. Overlays, panes, and scroll views that otherwise read cells
beneath them or are overlapped by merged layers stay merged so they draw identically to a
single-surface frame.

## Window translucency

`DesktopOptions::background_opacity` (`1.0` by default; `DesktopOptions::with_background_opacity`)
makes the window's default background translucent for the compositor while keeping text strokes
opaque and linear-corrected, and keeping distinct cell backgrounds, cards, modals, and selections
opaque. `DesktopOptions::translucent_cells` (`DesktopOptions::with_translucent_cells`) chooses
which cell backgrounds and native fills it reaches.

| `TranslucentCells` | Translucent cell backgrounds |
| --- | --- |
| `WindowBackground` (default) | Only the window background's color. |
| `Surfaces` | Also colors close to it: panels, selections, diff tints. Accents stay opaque, so the text on highlights, pills and title bars stays readable. |
| `All` | Every cell background except reversed cells. |

Text and reversed cells stay opaque. Fill glyphs (blocks, solid powerline shapes) follow their
color as a background would, and replace the cell under them, so caps and half blocks match the
surfaces they extend.
Painted overlay backgrounds still cover the application's lower layers at zero background opacity.
An overlay fade gradually reveals the lower layers.
Translucency requires a compositing display server (Wayland, or X11 with a running
compositor such as picom/KWin/Mutter); uncomposited X11 or adapters exposing only
`CompositeAlphaMode::Opaque` present opaque. Background blur is compositor-owned.

## Images

Images come from tui-lipan's `Image` widget and from programs in terminal panes that use the Kitty
graphics protocol.

- An image is drawn below or above the text of its cells, as the application places it, and always
  over cell backgrounds. Whatever is painted over it in cells, such as an overlay, hides it there.
- Transparency is blended in linear light, as Ghostty does.
- An image drawn at its own size shows pixel for pixel. Scaled up, it is interpolated between its
  pixels; scaled down, each window pixel is the average of the part of the image it covers.
- What is drawn over an image recolors it as it recolors the cells there: an overlay's backdrop
  (dim, tint, elevate), an effect scope, a fading layer. The GPU applies it, so a modal opening over
  a video costs nothing per frame, and the image is not uploaded again. Colors that only elevate,
  monochrome or palette effects mix are looked up at 64 levels a channel, at most two values off.
- An animation or a video in a pane redraws only the image. A window with still images draws nothing.

## Multiple windows

Applications can open, focus, and close additional OS windows through tui-lipan's optional
`HostServices` window requests (`open_window`, `focus_window`, `close_window`; terminals answer
`Unsupported`). Each OS window runs its own `HostedApp` on the shared event loop while sharing one
GPU device (`GpuContext`), pipelines, image budget, and per-scale font/glyph atlas (`FontPool`).
Wakers target individual windows so idle windows perform zero wakeups and zero redraws while a
sibling updates. Closing a non-last window frees its GPU surface and cached textures while keeping
the remaining windows open; closing the last window ends the event loop. Try the `multi_window`
example (`gallery multi_window`) for command-based detach and re-attach with live shared state.

## Memory

| Limit | Value |
| --- | --- |
| Images no longer shown, kept to show again | 320 MiB of GPU memory; the least recently shown go first |
| One image | 64 MiB (4096 by 4096 pixels) and the GPU's largest texture |

Images on screen are always kept. An image over its limit is drawn from a copy scaled down to fit.
