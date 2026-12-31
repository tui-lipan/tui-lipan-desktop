---
name: tui-lipan-host
description: >-
  Source map and verified facts for hosting tui-lipan outside a terminal: the run loop, host input
  events, the cell renderer, damage, retained image scenes, cursor, wakeups, TestBackend, the semantic
  tree and terminal emulation. Use before designing or changing anything in ../tui-lipan for this
  project, when consuming its frames or events here, or when mounting rozi natively.
---

# Hosting tui-lipan

This map follows the native renderer in the sibling checkout. Verify the anchors first.
If one fails, re-read that area and correct this skill.

```bash
.agents/skills/tui-lipan-host/scripts/check-anchors   # TUI_LIPAN_DIR and ROZI_DIR override ../
```

## Source map

| Concern | Where in tui-lipan |
| --- | --- |
| Run loop | `AppRunner::run` in `src/app/runner/terminal_loop.rs`; hosts drive `HostedApp` / `BoxedHostedApp` (`runner/hosted.rs`) |
| Multi-window requests | `HostServices::{supports_windows, open_window, focus_window, close_window}` and `WindowRequest` in `src/host/services.rs`; pane-gated in `src/host/gate.rs` |
| Window fonts | `HostServices::{supports_window_font, set_window_font, zoom_window}` in `src/host/services.rs`, settings in `src/host/font.rs`. Send `HostEvent::Resize` only when cell or grid dimensions change. Use `HostedApp::request_redraw()` to resend a full frame after a font change. |
| Loop events | `RunnerEvent` in `runner/mod.rs`; input arrives as `Host(HostEvent)` from every reader |
| Reading host input | `PlatformInputCoordinator` in `runner/terminal_loop.rs`: `UnixInputCoordinator` on Unix (`input_coordinator.rs`), crossterm on Windows, a separate inline reader |
| crossterm to tui-lipan events | `src/app/input/convert.rs`; types in `src/core/event.rs` |
| Pane key encoder (Kitty, modifyOtherKeys, legacy) | `src/widgets/terminal/keys.rs` |
| Preedit drawing | `src/render/tree/preedit.rs`; state on the runner (`set_preedit`) |
| Wake hook | `CommandWake::set_hook` in `src/callback.rs`; `CommandWakeHook` in `runner/terminal_loop.rs` |
| Terminal type and frame transaction | `HostBackend`, `HostFrame` in `src/backend/native_terminal.rs` |
| Painting the tree | `render` and `render_regions` in `src/render/tree/mod.rs`; widgets in `renderers/` |
| Row damage, partial repaint | `src/app/runner/render_service/` |
| Headless painting | `src/render/capture_render.rs` |
| Wanted image scene | `DesiredScene` in `renderers/image/native_scene.rs` |
| Committed host scene | `HostGraphicsScene` in the same file |
| Presentation reports | `src/widgets/terminal/presentation.rs` |
| Built-in box drawing and font raster | `src/capture/png/boxdraw.rs`, `font.rs` |
| Semantic tree | `src/automation/semantic.rs` (`SemanticTree`, `SemanticNodeId`, `SemanticText`, `SemanticRange`, `SemanticLive`) |
| Semantic actions & host hook | `HostedApp::semantics()` in `src/app/runner/hosted.rs`; `HostEvent::SemanticAction` routed in `src/app/runner/semantic_actions.rs` |
| Terminal emulation | `src/widgets/terminal/screen.rs` uses `NativeEngine` from lipan-vt |
| Terminal-only transitions | `terminal_transition.rs`, `terminal_handoff.rs`, `src/app/job_control.rs` |

rozi mounts its UI once, in `src/app/entry.rs` (`App::new()` then `.mount(AppRoot::new(..))`).

## Verified facts

- `Rect` is `i16`/`u16` cells, and `MouseEvent` is a cell. Sub-cell pointer positions exist only as a
  separate value next to the event.
- Terminal readers on Unix and Windows deliver `HostEvent` through `RunnerEvent::Host`.
- `KeyEvent` carries kind, physical key (W3C), unshifted char, typed text (`KeyText`, 15 bytes,
  longer goes as `HostEvent::Text`), modifier sides and lock states. Focus and shortcuts see only
  `is_dispatched()` keys; releases, lone modifiers and lock keys go only to a focused `Terminal`
  (`KeyHandler::every_key_event`), which forwards them per its program's Kitty flags and only for
  presses it got. `HostEvent::Preedit` is drawn at the focused caret and moves the caret area.
- `src/render/tree` paints into a native `Frame` per surface. The cells in
  `lipan_render::buffer` own glyph occupancy, underline shape and color, coverage and links.
  Use `CellGrid` and `CellRef` in the host. For cursor damage and full or partial paints,
  check `src/app/presentation.rs` and `src/app/runner/render_service/host_screen.rs`.
- `DesiredScene` is staged in thread-locals, and more than 512 regions switches Kitty rendering to
  composition. A scene is committed only after a successful flush.
- Image occlusions, backdrops and several style scopes are thread-local guards around `render`.
- The web backend presents `TestBackend` captures to xterm.js as ANSI differences.
- `CommandWake` already runs a hook from whichever thread notifies. It is crate-private.
  `HostedApp` sets `wake_on_dispatch` outside `advance()` (suppressed inside `advance()`) so
  cross-window `Link::send` wakes an idle sibling window without spurious self-wakes.

- On macOS, `DesktopOptions::with_open_documents` receives local paths from the window
  crate's AppKit adapter after the initial mount. Keep the winit application delegate in place.

## Checking idle work

Use `scripts/gate-b --metrics idle --runs 1 --idle-seconds 5` for a short isolated check.
If commits stay at zero but switches increase, compare the context switch counters in
`/proc/<pid>/task/<tid>/status` for the benchmark process. The Wayland drag reader in
`crates/window/src/dnd/wayland.rs` waits on the display and a shutdown eventfd.
Keep it asleep between events.

## TestBackend as a temporary host

Public: `new_with_app_and_viewport`, `send_key`, `send_key_repeat`, `send_mouse`, `send_paste`,
`set_viewport`, `pump`, `advance`, `render`, `capture_frame`. Limits:

- The public constructors use a controlled clock: call `advance` with real elapsed time.
- No public waker for background commands. The renderer demo only pumps on host events and its
  animation deadline. A general app with background commands would need to poll `pump`.
- `capture_frame` repaints everything and allocates a `String` per cell. Use `capture_frame_into` to reuse strings.
- Blink, spinner and image cycles of the live runner do not run, and framework side effects such as
  clipboard writes are not all applied.
- The cells under a visible `CapturedImage` hold half blocks; use its `underlying_cells`.
- `FrameScene` (in `crates/desktop/src/scene.rs`) converts `tui_lipan::host::PresentationFrame`
  into a retained `render::Scene` using per-surface `Damage::Rows` and retains OSC 8 hyperlink runs
  per row. It converts a surface's images only when `images_changed` (or the surface is new) and
  keeps each shown image's `ImageSource`. The old `TestBackend`/`CaptureScene` path is gone.
- With `native-render`, set `HostProfile::native_rendering` to request borders and controls.
  Keep `native_text` (labels and individual lines) and `native_paragraphs` (document prose)
  independent. Both default to false in desktop windows and offscreen captures.
  Always consume `Surface::primitives` for embedded panes, even with native drawing off.
  Changed or removed commands trigger full damage for the affected surface. Remap pointers through
  the shaped text before dispatch. Embedded labels reuse their source rows, so refresh the
  lifted ink on row damage even when commands are unchanged. Resolve label protection after
  assembling the surfaces and image placements.
- With `HostProfile::native_paragraphs`, measure uncompressed lines with `Fonts::measure_line`.
  Replace the whole primitive range only on success. Keep `NativeHitMap` with the final glyph
  clusters. Call `HostPointer::set_text_hit` before changing the event coordinates. Use
  `Surface::input_origin` for the source position during pixel scroll.
- Pane owners opt into accessibility and positioned drops per connection. Keep unpositioned
  file batches with the outer app. Never clamp a drop in window padding onto a pane.

## Images for a host

- `ImageScene::source(key)` hands out an `ImageSource` (an `Rc` of the recorded pixels) a host may
  keep; its `pixels()` lends `ImagePixels<'_>` without copying.
- A backdrop or effect over an image leaves its source alone: `ImagePlacement::recolored` names
  areas with `RecolorKey`s, and `ImageScene::recolor` lends the `RecolorTable` (channels, or a
  64-level cube when layers mix channels). Tables are built lazily in `host_scene.rs`
  (`RecolorLayers`) and kept by key in `HostImages`. The terminal path still recolors pixels.
- Keys of sources that stop showing are kept for 256 more (`RETIRED_KEYS` in
  `src/app/host_images.rs`), so a GIF loop or an image scrolled back reuses its texture.
- A pane's new picture at the same place reaches a host without a paint
  (`refresh_host_graphics` in `render_service/host_screen.rs`, counted as `graphics_direct`).
  Recolored ones too; anything moved or added still paints the pane's top row.
- An animated `Image` widget's next frame does the same on a host: the ticker marks
  `DirtyLevel::ImageFramesOnly` (any other change in the frame makes it `PaintOnly`), and
  `refresh_host_image_frames` swaps the frame into the recorded image when it is the same source
  at the same size. Terminals still mark a paint.
- Use tui-lipan's `image` feature for host image tests. The desktop lockfile tracks
  the published framework. Use the [local override](../../instructions/framework.md#iterating-on-unreleased-framework-work)
  for measurements against an unreleased renderer and keep the registry lockfile for CI.

## Dependency facts

- winit 0.31 is in beta; the latest stable is 0.30.13. `accesskit_winit` 0.34.2 requires winit 0.30.5+
  and `accesskit` 0.25.2.
- `accesskit_unix` 0.24.1 depends on `atspi` 0.29 / `zbus` 5.19, which carry three `unmaintained`
  crate-consolidation advisories (`RUSTSEC-2026-0370` `zvariant`, `RUSTSEC-2026-0371` `zbus_names`,
  `RUSTSEC-2026-0372` `zvariant_derive`; merged into `zbus` 6, ignored in `deny.toml`).
  `crates/window` stays on `zbus` 6.10 for notifications/portal color scheme; sharing `zbus` waits
  on upstream `atspi`/`accesskit_unix`.
- cosmic-text 0.19 discovers fonts through fontdb, which parses them with the unmaintained
  ttf-parser (ignored in `deny.toml`).
- Unchecked: input-to-light measurement on Wayland, wgpu on software adapters in CI for all three
  platforms, cosmic-text's color emoji formats.
