# Input

The native renderer demo forwards keys, repeats, clicks, drags and scrolling to tui-lipan.
The window host supplies the logical key, physical key and modifiers. It keeps both scroll
axes in the platform's units and can report the pointer's position within a cell.

The demo sends vertical wheel steps to tui-lipan. With a precision touchpad, it accumulates
pixel movement until it crosses a cell height.
