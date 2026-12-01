# Input

The desktop frontend translates platform input into `tui_lipan::host::HostEvent` values and drives
`HostedApp`:

- **Keyboard**: logical keys, press/repeat/release, standalone modifier keys (`LeftShift` through
  `RightSuper` and `AltGraph`), and held modifiers. Committed text from an input method
  (`Ime::Commit`) and multi-scalar composed key text are delivered as `HostEvent::Text` (never
  alongside a duplicate key event) so text reaches focused inputs and terminal panes without
  triggering single-key shortcuts. Full keyboard protocol and IME preedit are milestone 6.
- **Pointer**: cell coordinates, sub-cell physical pixel offsets, button press/release/drag, motion,
  and pointer leave.
- **Scroll**: vertical and horizontal wheel notches (`Notches`) and trackpad pixel deltas (`Pixels`)
  are forwarded unrounded with their cell position, sub-cell offset, and modifiers so `tui-lipan`
  owns fractional accumulation and direction-reversal resets.
- **Window state**: focus changes, cell-aware resizes, scale changes, color scheme updates, palette
  updates, and close requests (which the application answers via `Component::on_close_requested`).

## Clipboard

The frontend exposes the native clipboard and (on Linux) primary selection through `HostServices`:
text, RGBA images (PNG-encoded for `tui-lipan`), and file lists. Writes enqueue onto the clipboard
owner thread without blocking the event loop and stay owned while the window lives. Reads enforce a
bounded deadline so a stalled peer cannot hang the window.

## Drag and drop

Hovering, cancelling and dropping files onto the window are supported on X11, macOS and Windows.
Dropped files are delivered as `HostEvent::FilesDropped` and also exposed to `tui-lipan`'s
drag-and-drop service as `text/uri-list`. Wayland file drops and plain-text drops are not yet
supported (winit 0.30 limitation).
