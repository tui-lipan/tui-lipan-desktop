# Input

The desktop frontend translates platform input into `tui_lipan::host::HostEvent` values and drives
`HostedApp`:

- **Keyboard**: every key the platform reports, with its press, repeat and release, where it is
  (the physical key, whatever the layout), the text it typed (Shift, AltGr and dead keys applied),
  which side of each modifier is held, and lock states where a key shows them. Applications see
  presses and repeats; a terminal pane passes releases, modifiers on their own and lock keys to a
  program that asked for them through the Kitty keyboard protocol. `Ctrl+C` interrupts on any
  layout.
- **Input methods**: what an input method composes shows underlined at the focused input or pane's
  caret, the clause it converts highlighted as selected text, and its candidate window opens beside
  it. In an input the rest of the line moves aside; in a pane the composition covers what follows,
  as in a terminal. Only committed text is typed or reaches a pane's program. The input method is
  enabled while the focused widget has a caret. Enabling or disabling it waits until any held
  mouse buttons and shortcut modifiers are released. On sway, a window that opened before the seat had
  any keyboard gets no input method until its focus moves away and back (a sway bug).
- **Pointer**: cell coordinates, sub-cell physical pixel offsets, button press/release/drag, motion,
  and pointer leave. Besides left, right and middle, the back and forward side buttons are reported
  everywhere, and buttons 10 and 11 on X11 and macOS.
- **Scroll**: vertical and horizontal wheel notches (`Notches`) and trackpad pixel deltas (`Pixels`)
  are forwarded unrounded with their cell position, sub-cell offset, and modifiers so `tui-lipan`
  owns fractional accumulation and direction-reversal resets.
- **Window state**: focus changes, cell-aware resizes, scale changes, color scheme updates, observed
  palette updates, effective render palette overrides (`HostServices::set_render_palette`, keeping
  symbolic colors and drag labels aligned with the active app theme without overwriting the
  observed host palette), and close requests (which the application answers via
  `Component::on_close_requested`).

## Keyboard layouts

Key handling is checked against keys recorded on Linux (Wayland) with US, Polish, German, French
(AZERTY) and Russian layouts. On Windows, a key that types text with AltGr is text, not
`Ctrl+Alt`. Recordings from X11, macOS and Windows, and Japanese, Chinese and Korean input
methods, are not yet checked.

### macOS Option keys

Option enters the text it composes in your keyboard layout. For example, Option+A types
`ą` on Polish Pro. Option+Enter, Option+Backspace and Option+arrow still act as Alt shortcuts.

Use `DesktopOptions::with_macos_option_as_alt` with `MacosOptionAsAlt::Left`, `Right` or `Both`
to reserve Option keys for Alt shortcuts. The default `None` lets both Option keys compose
text. For Polish Pro and other Option-based layouts, use `None` or `Left` to keep the right
Option key available for typing.

## Clipboard

The frontend exposes the native clipboard and (on Linux) primary selection through `HostServices`:
text, RGBA images (PNG-encoded for `tui-lipan`), and file lists. Writes enqueue onto the clipboard
owner thread without blocking the event loop and stay owned while the window lives. Reads enforce a
bounded deadline so a stalled peer cannot hang the window.

## Drag and drop

On Wayland, macOS and Windows, a window speaks `tui-lipan`'s drag-and-drop protocol both ways, as a
terminal that supports it would:

- An app that accepts drops gets their position, offered types and data. Files dropped on a window
  that does not accept drops arrive as `HostEvent::FilesDropped`.
- An app drags out by offering a drag while the left button is held, either in answer to a
  `DragGesture` or on its own. The drag image beside the pointer is the app's picture, or its text
  label drawn in the window's font and colors.

On macOS and Windows, a drag out carries only the types the app sent ahead with `PresentData`, and
keeps its first image. On macOS, a window receives types beyond files and text only when its app
lists them in `AcceptDrops`. A drop onto a window is always a copy: the app is offered only `Copy`,
because both systems settle a drop before the app has finished it, and a source told of a move
deletes its original.

With `native-pane`, a host that accepts drops can also call
`PaneFrameHandle::drag_and_drop(true)` on a trusted local pane with an input queue.
The receiving app must opt in with `Component::accepts_direct_drops`. Dropping text or local
files over that pane delivers a copy to the embedded app's
`Component::on_direct_drop` in pane coordinates. A refused transfer never becomes pasted text.
Drops without a position stay with the outer app.

On X11, dropping files onto the window delivers `HostEvent::FilesDropped`, and `tui-lipan`'s
drag-and-drop service sees them as `text/uri-list`. Text drops and dragging out are not supported
there yet.

## Open documents from macOS

Use `DesktopOptions::with_open_documents` to receive local files and folders from Finder, the
Dock, or `open -a`. Declare the document types in your app bundle's `Info.plist`. The callback
runs on the event-loop thread after the first window mounts, including requests that started the app.
