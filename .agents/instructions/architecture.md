# Architecture

tui-lipan produces frames of cells and images and consumes host events. This repository is a host:
it supplies a window, events and pixels. It makes no UI decisions.

## Crates

```
tui-lipan-desktop ──► tui-lipan-desktop-window ──► winit
        │                        └──────────────► tui-lipan
        ├───────────► tui-lipan-desktop-render ──► wgpu
        │                        └──► tui-lipan-desktop-text ──► cosmic-text
        └───────────► tui-lipan
```

| Crate (directory) | Owns | Must not |
| --- | --- | --- |
| `tui-lipan-desktop-text` (`crates/text`) | Font discovery and fallback, cell metrics, shaping, rasterization, built-in box drawing, atlas packing | Know about windows, GPUs or tui-lipan; decide how many cells a grapheme occupies |
| `tui-lipan-desktop-render` (`crates/render`) | The scene types, wgpu device and pipelines, atlas upload, image textures, composition, damage, offscreen capture | See window events or tui-lipan types; read clocks to animate |
| `tui-lipan-desktop-window` (`crates/window`) | The winit event loop, windows, scale factor, event translation, IME, clipboard and other host services | Draw; interpret shortcuts; depend on the renderer |
| `tui-lipan-desktop` (`crates/desktop`) | The public API, and converting tui-lipan frames to scenes | Contain policy that belongs to a lower crate |

`deny.toml` enforces the edges to external crates: `cargo deny check bans` fails when a crate other
than the listed one depends on wgpu, winit, cosmic-text, tui-lipan, ratatui or crossterm directly.
A need that crosses an edge means the design is wrong: move the code to the layer that owns it.

Applications depend on `tui-lipan-desktop` only.

## Data flow

1. winit delivers a native event. `window` translates it to a tui-lipan host event.
2. `desktop` dispatches it to the runtime. Background work wakes the loop through the event-loop
   proxy; nothing polls.
3. The runtime updates, lays out and paints cells, then yields a presentation frame with damage.
4. `desktop` converts the damaged part to the scene: resolved colors, glyph keys, pixel rectangles.
5. `render` draws and presents. Success is reported back to the runtime; tui-lipan treats a frame
   as shown only then.
6. The runtime names its next deadline, and the loop sleeps until that or an event.

## Threads

- The event loop, runtime and scene conversion run on the main thread. macOS requires it for the
  loop, and tui-lipan state is `Rc`/`RefCell`.
- PTY and session I/O stay on the threads tui-lipan and rozi already use.
- Rasterization may move off-thread only with a measurement that shows it stalls a frame.

## Code rules

- Errors: `thiserror` enums per crate; no `unwrap`/`expect` outside tests (clippy enforces it).
- Units are types: cell, logical pixel and physical pixel coordinates never mix as bare numbers.
- Enums over booleans and `Option` pairs for state. Make invalid states unrepresentable.
- Recoverable GPU states (lost device, outdated surface, out of memory) are handled, not panics.
- One module, one responsibility. No speculative machinery: build for the roadmap.


Unsafe code is denied throughout the workspace except in
`crates/window/src/activation/wayland.rs`. Winit 0.30 accepts a launch token only during
window creation. The adapter borrows winit's live display and surface for
`xdg_activation_v1.activate`. Remove the exception when winit can apply an activation token
to an existing window. The check script rejects other unsafe-code allowances.
