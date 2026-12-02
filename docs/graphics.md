# Graphics

The window draws everything an application paints on the GPU, at the display's physical pixels:
cells, all five underline styles with their own colors, strikethrough, cursors, overlays with their
opacity, and images.

## Images

Images come from tui-lipan's `Image` widget and from programs in terminal panes that use the Kitty
graphics protocol.

- An image is drawn below or above the text of its cells, as the application places it, and always
  over cell backgrounds. Whatever is painted over it in cells, such as an overlay, hides it there.
- Transparency is blended in linear light, as Ghostty does.
- An image drawn at its own size shows pixel for pixel. Scaled up, it is interpolated between its
  pixels; scaled down, each window pixel is the average of the part of the image it covers.
- An overlay's backdrop (dim, tint) recolors the images under it as it recolors the cells.
- An animation or a video in a pane redraws only the image. A window with still images draws nothing.

## Memory

| Limit | Value |
| --- | --- |
| Images no longer shown, kept to show again | 320 MiB of GPU memory; the least recently shown go first |
| One image | 64 MiB (4096 by 4096 pixels) and the GPU's largest texture |

Images on screen are always kept. An image over its limit is drawn from a copy scaled down to fit.
