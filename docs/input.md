# Input

The native renderer demo forwards keys, repeats, clicks, drags and scrolling to tui-lipan.
The window host supplies the logical key, physical key and modifiers. It keeps both scroll
axes in the platform's units and can report the pointer's position within a cell.

The demo sends vertical wheel steps to tui-lipan. With a precision touchpad, it accumulates
pixel movement until it crosses a cell height.

## Clipboard

The window host supports reading, writing and clearing text, RGBA images and file lists on the
standard clipboard, plus the primary selection on Linux. Contents copied by the application remain
available while the window runs. Reads time out if another application does not respond.

## Drag and drop

Hovering, cancelling and dropping files onto the window is supported on X11, macOS and Windows.
Multiple files dragged together arrive as a single list. Wayland file drops and plain-text drops
are not yet supported.
