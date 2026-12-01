# Input

The desktop frontend translates platform input into `tui_lipan::host::HostEvent` values and drives
`HostedApp`:

- **Keyboard**: logical keys, press/repeat/release, standalone modifier keys (`LeftShift` through
  `RightSuper` and `AltGraph`), and held modifiers. Committed text from an input method
  (`Ime::Commit`) and multi-scalar composed key text arrive as paste events so text reaches focused
  inputs without triggering single-key shortcuts. Full keyboard protocol and IME preedit are
  milestone 6.
- **Pointer**: cell coordinates, sub-cell physical pixel offsets, button press/release/drag, motion,
  and pointer leave.
- **Scroll**: both vertical and horizontal scroll deltas are supported. Until `tui-lipan` gains a
  native pixel-scroll event, fractional line and pixel deltas accumulate per axis (resetting on
  direction reversal) into discrete scroll notches.
- **Window state**: focus changes, cell-aware resizes, scale changes, color scheme updates, palette
  updates, and close requests (which the application answers via `Component::on_close_requested`).

## Clipboard

The frontend exposes the native clipboard and (on Linux) primary selection through `HostServices`:
text, RGBA images (PNG-encoded for `tui-lipan`), and file lists. Writes enqueue onto the clipboard
owner thread without blocking the event loop and stay owned while the window lives. Reads enforce a
bounded deadline so a stalled peer cannot hang the window.

## Drag and drop

Hovering, cancelling and dropping files onto the window are supported on X11, macOS and Windows.
Dropped files are exposed to `tui-lipan`'s drag-and-drop protocol as `text/uri-list` and served when
the application requests the drop payload. Wayland file drops and plain-text drops are not yet
supported (winit 0.30 limitation).
