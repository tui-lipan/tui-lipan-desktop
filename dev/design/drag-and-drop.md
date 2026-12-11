# Drag and drop

tui-lipan already speaks drag and drop as kitty's OSC 72 protocol: an app sends
`ProgramCommand`s through `HostServices::drag_and_drop` and receives `TerminalEvent`s as
`HostEvent::DragAndDrop`. `Element::host_drag`, drop registrations and the multiplexer router are
built on it. A desktop window plays the terminal's part, natively.
[Protocol](https://sw.kovidgoyal.net/kitty/dnd-protocol/)

Today the desktop answers `supports_drag_and_drop() == false`. Winit 0.30 gives file drops on
X11, macOS and Windows (no positions, no text) and nothing on Wayland.

## Shape

- `window::dnd` owns one process-wide service. A drag spans windows, and on Wayland one data
  device serves every surface of the client.
- A platform-neutral core keeps the protocol state per window:
  - whether it accepts drops, and the extra MIME types it registered;
  - whether it offers drags, and the pending offer (operations, MIME types, data sent ahead, images);
  - the drop in progress (offer, MIME types, outstanding data requests);
  - the drag in progress (source, accepted type, action).
- It converts pixels to cells with the window's viewport, and turns platform callbacks into
  `TerminalEvent`s.
- A backend per platform does the native work:
  - start a drag with MIME types, operations and an image;
  - answer a hovered drop with an operation and types;
  - read a dropped type;
  - write a requested type;
  - finish or cancel.
- Data never crosses the event thread synchronously. Reads and writes use pipes or platform
  buffers on worker threads, which wake the window the way the clipboard service does.
- The bridge in `desktop` routes commands to the service with the window id, and turns events
  into `HostEvent::DragAndDrop`.
- `supports_drag_and_drop()` is true where a backend is available.

## Gestures

A window that offers drags gets `DragGesture` when a button press moves past the drag threshold,
as in kitty. The desktop also accepts `Offer` and `StartDrag` at any point while a button is
held, so an app can turn its own pointer drag into a native one when the pointer leaves the
window. Rozi does this to drag a pane into another window.

A drag out ends canceled (`y=1`) only when the user pressed Esc or the app canceled it. One that
nothing took finishes with `o=0`, so an app can tell the two apart. Windows sees Esc in
`QueryContinueDrag`, macOS ends the session on the key event, and Hyprland leaves keys to the
focused window, which ends the drag itself. Mutter and KWin take Esc and cancel the drag, as they
do one dropped where nothing took it, so a `cancelled` from them is ambiguous. It counts as a drop
on nothing only after `dnd_drop_performed` (KWin sends it before cancelling a release) or on
Hyprland (told by its `hyprland_*` globals); otherwise it is a cancel, which keeps what was dragged
in place. On GNOME, a drop on nothing therefore ends as a cancel.

## Wayland

- Bind `wl_data_device_manager`, the seat, `wl_compositor` and `wl_shm` on winit's connection,
  using the scoped foreign-display wrapper the activation adapter uses, with a queue of our own.
  Drain that queue as part of host dispatch.
- Drag source: `start_drag` needs the serial of the button press that holds the implicit grab.
  - Mutter and KWin send the same serial to every pointer object of the client, so a pointer
    bound on our queue sees it.
  - Hyprland sends each seat object its own serial, but does not check `start_drag` serials.
  - Activation tokens are the exception: Hyprland checks them against winit's seat object, and
    winit 0.30 asks for a token without a serial, so on Hyprland a window we focus is only marked
    urgent.
- Drag image: an `wl_shm` buffer on an icon surface, drawn from `PresentImage` (RGBA, or text
  rendered with the window's fonts).
- Drop target: `wl_data_offer` with enter, motion, drop and leave, `accept`, and
  `set_actions` from `DropStatus`. `receive` into a pipe read on a worker thread.
- Source writes: `send` on a worker thread, from data sent ahead or from `DragDataRequested`.
- Files are `text/uri-list` both ways.

## macOS

- Drop target: winit registers the window for file names. Each window gets a view of ours over
  winit's view, registered for file URLs, strings, and the types its app lists in `AcceptDrops`;
  AppKit prefers it to the window. Its `hitTest:` returns nil, so mouse events reach winit's view.
  - Other MIME types travel as `dev.tui-lipan.mime.` plus the MIME type, every byte but letters
    and digits written `-xx` in hex.
  - As with OLE, the view answers with the app's last `DropStatus`; `draggingUpdated` brings a
    newer one. Every type is read in `performDragOperation`.
  - Drops are offered as copies only (`Copy`, or `Generic` from a source that allows only that),
    as on Windows: AppKit settles the drop when `performDragOperation` returns.
- Drag source: `beginDraggingSessionWithItems:event:source:` from the current mouse event, or one
  made at the pointer. Pasteboard items hold the data sent ahead: AppKit asks for data during the
  drop, sooner than the app can answer `DragDataRequested`. Each local file of a `text/uri-list` is
  an item of its own. The session is not modal and keeps its first image; it cannot be ended
  early, so a cancelled drag only stops reporting.
- To verify in the macOS lab.

## Windows

- Drop target: winit's drag and drop is off; each window registers an `IDropTarget` of ours.
  Types are `CF_HDROP` (`text/uri-list`), `CF_UNICODETEXT` (`text/plain`), and registered formats
  named like MIME types.
  - OLE wants each answer at once. The target answers with the app's last `DropStatus`; a newer
    one reaches the next `DragOver`. A drop the app has not accepted reaches it as a leave.
  - Every type is read during `Drop`: the source's data object need not outlive it. A drop whose
    chosen type could not be read is answered with no effect.
  - Drops are offered as copies only. OLE takes the effect when `Drop` returns, before the app
    reads the data or sends `FinishDrop`, and a source told of a move deletes its original (with
    files, the very files whose paths the app got). Moves would need `IDataObjectAsyncCapability`,
    which defers the result to `EndOperation`, and only sources that support it.
- Registered MIME types travel as streams (`TYMED_ISTREAM`), whose size is exact; a global block
  may be longer than its data. Drops read either medium; a foreign global block is read whole.
- Drag source: the shell's data object (`SHCreateDataObject`) holds the data sent ahead, so a
  drag carries nothing else. The shell's drag helper shows the first image.
  - `DoDragDrop` runs a modal loop. It starts from a message to a message-only window of ours,
    outside winit's handler, so winit keeps delivering events inside it. Winit sends no
    `about_to_wait` there: the host runs its pass on each service wake-up while the drag runs,
    and a 16 ms timer wakes it for animations.
- To verify in the Windows lab.

## X11

XDND is out of scope for now. X11 keeps winit's file drops (`FilesDropped`).

## Order

1. Core, bridge and a Wayland drop target. Files and text from other apps arrive as protocol
   events. Rozi gets file drops on Wayland.
2. Wayland drag source with an image. `Element::host_drag` works. Rozi drags panes between its
   windows.
3. Windows: drop target, then source.
4. macOS: drop target, then source.

Each step needs a lab check on the real platform before it is called done.
