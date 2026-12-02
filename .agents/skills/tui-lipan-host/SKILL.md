---
name: tui-lipan-host
description: >-
  Source map and verified facts for hosting tui-lipan outside a terminal: the run loop, host input
  events, the cell renderer, damage, retained image scenes, cursor, wakeups, TestBackend, the semantic
  tree and terminal engines. Use before designing or changing anything in ../tui-lipan for this
  project, when consuming its frames or events here, or when mounting rozi natively.
---

# Hosting tui-lipan

Facts were checked in tui-lipan 0.50.0 and rozi 0.2.1 sources. Verify the anchors first; if one
fails, re-read that area and correct this skill:

```bash
.agents/skills/tui-lipan-host/scripts/check-anchors   # TUI_LIPAN_DIR and ROZI_DIR override ../
```

## Source map

| Concern | Where in tui-lipan |
| --- | --- |
| Run loop | `src/app/runner/mod.rs`, `AppRunner::run` (over 1,200 lines) |
| Loop events | `RunnerEvent` there; `Terminal(CEvent)` holds a crossterm event |
| Reading host input | `PlatformInputCoordinator` in the runner: Termina on Unix (`input_coordinator.rs`), crossterm on Windows, a separate inline reader |
| crossterm to tui-lipan events | `src/app/input/convert.rs`; types in `src/core/event.rs` |
| Wake hook | `CommandWake::set_hook` in `src/callback.rs`; `CommandWakeHook` in the runner |
| Terminal type and frame transaction | `HostBackend`, `HostFrame` in `src/backend/ratatui_backend/native_terminal.rs` |
| Painting the tree | `render` and `render_regions` in `src/backend/ratatui_backend/render/mod.rs`; widgets in `renderers/` |
| Row damage, partial repaint | `src/app/runner/render_service/` |
| Headless painting | `src/backend/ratatui_backend/capture_render.rs` |
| Wanted image scene | `DesiredScene` in `renderers/image/native_scene.rs` |
| Committed host scene | `HostGraphicsScene` in the same file |
| Presentation reports | `src/widgets/terminal/presentation.rs` |
| Built-in box drawing and font raster | `src/capture/png/boxdraw.rs`, `font.rs` |
| Semantic tree | `src/automation/semantic.rs` (`SemanticTree`, `SemanticNodeId`, `SemanticText`, `SemanticRange`, `SemanticLive`) |
| Semantic actions & host hook | `HostedApp::semantics()` in `src/app/runner/hosted.rs`; `HostEvent::SemanticAction` routed in `src/app/runner/semantic_actions.rs` |
| Terminal engines | `src/widgets/terminal/screen/engine/mod.rs` |
| Terminal-only transitions | `terminal_transition.rs`, `terminal_handoff.rs`, `src/app/job_control.rs` |

rozi mounts its UI once, in `src/app/entry.rs` (`App::new()` then `.mount(AppRoot::new(..))`).

## Verified facts

- `Rect` is `i16`/`u16` cells, and `MouseEvent` is a cell. Sub-cell pointer positions exist only as a
  separate value next to the event.
- On Unix, Termina's events are mapped to crossterm's before the loop sees them, so both readers meet
  at `RunnerEvent`.
- `KeyEvent` is a code and modifiers: no press, repeat or release, no physical key. Releases are used
  only to track modifiers. There is no preedit event.
- `render` paints into one `ratatui::Frame` in painter's order, overlays last. Nothing keeps the cells
  an overlay covers.
- A UI frame has one underline flag per cell. Capture reports `Single` for those cells and drops
  ratatui's hidden-text modifier. Terminal engine captures retain all five underline styles.
- `DesiredScene` is staged in thread-locals, and more than 512 regions switches Kitty rendering to
  composition. A scene is committed only after a successful flush.
- Image occlusions, backdrops and several style scopes are thread-local guards around `render`.
- The web backend is `TestBackend` to ANSI to xterm.js. It is not a native renderer.
- `CommandWake` already runs a hook from whichever thread notifies. It is crate-private.

## TestBackend as a temporary host

Public: `new_with_app_and_viewport`, `send_key`, `send_key_repeat`, `send_mouse`, `send_paste`,
`set_viewport`, `pump`, `advance`, `render`, `capture_frame`. Limits:

- The public constructors use a controlled clock: call `advance` with real elapsed time.
- No public waker for background commands. The renderer demo only pumps on host events and its
  animation deadline. A general app with background commands would need to poll `pump`.
- `capture_frame` repaints everything and allocates a `String` per cell.
- Blink, spinner and image cycles of the live runner do not run, and framework side effects such as
  clipboard writes are not all applied.
- The cells under a visible `CapturedImage` hold half blocks; use its `underlying_cells`.
- `FrameScene` (in `crates/desktop/src/scene.rs`) converts `tui_lipan::host::PresentationFrame`
  into a retained `render::Scene` using per-surface `Damage::Rows` and retains OSC 8 hyperlink runs
  per row. The old `TestBackend`/`CaptureScene` path has been removed.

## Dependency facts

- winit 0.31 is in beta; the latest stable is 0.30.13. `accesskit_winit` 0.34.2 requires winit 0.30.5+
  and `accesskit` 0.25.2.
- `accesskit_unix` 0.24.1 depends on `atspi` 0.29 / `zbus` 5.19, which carry three `unmaintained`
  crate-consolidation advisories (`RUSTSEC-2026-0370` `zvariant`, `RUSTSEC-2026-0371` `zbus_names`,
  `RUSTSEC-2026-0372` `zvariant_derive`; merged into `zbus` 6, ignored in `deny.toml`).
  `crates/window` stays on `zbus` 6.6 for notifications/portal color scheme; sharing `zbus` waits
  on upstream `atspi`/`accesskit_unix`.
- cosmic-text 0.19 discovers fonts through fontdb, which parses them with the unmaintained
  ttf-parser (ignored in `deny.toml`).
- Unchecked: input-to-light measurement on Wayland, wgpu on software adapters in CI for all three
  platforms, cosmic-text's color emoji formats.
