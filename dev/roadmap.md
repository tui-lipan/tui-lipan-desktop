# Roadmap

The goal: tui-lipan applications run natively with everything they do in a terminal, plus what only
a native host can do, from one widget implementation. rozi is the proof. Milestones are ordered by
dependency. Each one ends finished, tested where tests earn their place, and documented.

Architecture: [`.agents/instructions/architecture.md`](../.agents/instructions/architecture.md).
Designs: [presentation](design/presentation.md), [runner](design/runner.md),
[evaluation](design/evaluation.md).

## Status

Update this table in the commit that starts or finishes an item. List what is still open under the
milestone.

| Milestone | Repository | Status | User docs |
| --- | --- | --- | --- |
| 1. Text and renderer | here | Done | `docs/fonts.md` |
| **Gate A: text quality** | | Passed | |
| 2. Presentation contract | tui-lipan | Done, in tui-lipan 0.51.0 | tui-lipan docs |
| 3. Host-neutral runner | tui-lipan | Done, in tui-lipan 0.51.0 | tui-lipan docs |
| 4. Desktop frontend | here | Done, in tui-lipan-desktop 0.1.0 | `docs/getting-started.md`, `docs/input.md` |
| **Gate B: real-path performance** | | Passed | |
| 5. Images | both | Done, in tui-lipan-desktop 0.1.0 | `docs/graphics.md` |
| 6. Keyboard and IME | both | Done on Linux, in tui-lipan-desktop 0.1.0 | `docs/input.md` |
| 7. rozi desktop | rozi | Done on Linux, on rozi branch `feat/desktop-api` | rozi docs |
| 8. Accessibility | both | Done, in tui-lipan-desktop 0.1.0 | `docs/accessibility.md` |
| 9. Platforms and packaging | here, rozi | Linux checked; macOS and Windows lab checks run, hands-on and packaging open | `docs/platforms.md` |
| 10. Native motion | both | Done, in tui-lipan 0.51.0 and tui-lipan-desktop 0.1.0 | `docs/graphics.md` |

2 and 3 may proceed in parallel after gate A. 5, 6 and 8 are independent of each other after gate B.
7 needs 5 and 6.

## 1. Text and renderer

The final `text` and `render` crates, fed by captured frames until the contract exists.

- Cell metrics at any scale factor; font discovery, fallback, bold and italic faces.
- Shaping on cells, emoji, Nerd Font fitting, all underline styles, strikethrough.
- Built-in box drawing, blocks, braille, legacy computing, Powerline and git graph glyphs.
- Bounded atlas; scene types; cell, glyph, decoration and cursor passes; damage.
- Offscreen rendering to PNG, with reference scenes in CI on a software adapter.
- The interactive [renderer demo](../docs/getting-started.md) runs in a window, in a terminal,
  and offscreen. The example goes away in milestone 4.
- Mount rozi's `AppRoot` in `TestBackend` on a throwaway branch.
- Side-by-side captures with Ghostty for gate A.

## 2. Presentation contract

[presentation.md](design/presentation.md), with one surface.

- Crate-owned cell access with the sparse side table; underline styles survive a UI frame.
- Damage in the frame; acknowledged presentation.
- The image scene owned by the frame; Kitty rules moved to the terminal presenter.
- The terminal frontend presents through the contract, byte-identical.

## 3. Host-neutral runner

[runner.md](design/runner.md), steps 1 to 8.

## 4. Desktop frontend

- `tui-lipan-desktop` API: run a mounted app in a window.
- Event loop, waker, deadlines; window lifecycle, scale, multi-display moves, color scheme, palette.
- Keyboard, pointer with sub-cell positions, pixel scroll, clipboard and primary selection, drag and
  drop, title, pointer shape, URLs, notifications.
- Damage-aware presenting; lost device and outdated surface recovery; offscreen capture of a running
  window for the capture skill.
- tui-lipan's examples run unchanged, as the gallery for gate B.

Open:

- A release of `tui-lipan` with `tui_lipan::host`, so this lands on `main` without the local path
  override.

Gate B (2026-12-02, [measurements](measurements/gate-b-2026-12-02.md)): passed against Ghostty on
every metric, judged by the orchestrator. One exception accepted: with 4 or 16 flooding panes the
median key-to-frame was 24-25 ms against 16-17 ms (p99 equal). Each key waited for the panes'
output tui-lipan took up before and after it and while it drew. Input now comes first and its frame
is drawn before more output is taken: 5.1 ms (4 panes) and 5.8 ms (16), throughput unchanged
(interleaved A/B on a shared machine, 2026-12-02). The user waived the confirmation by rozi users. Latency is to queue-present, not to light.

## 5. Images

Textures from the frame's scene: terminal images, the image widget, transparency, z order, occlusion,
animation, video-rate updates, bounded memory. Image effects that rewrote pixels for the host
now recolor them on the GPU.

Open:

- Measured on a quiet machine ([2026-12-02](measurements/2026-12-02-quiet.md)): 1080p video at 60 fps
  in a pane costs 12.8 % CPU (Ghostty 11.5 %), 0.51 ms per frame, no dropped frames; a dimming
  modal over it adds 0.03 ms on the GPU, where the CPU path took 8.5 ms (dim) to 91 ms (elevate).
  Nothing open.

## 6. Keyboard and IME

- tui-lipan's `KeyEvent` gains press, repeat and release, physical key and modifier sides, and panes
  forward what their child's Kitty keyboard mode asks for. Breaking, in tui-lipan.
- Preedit in tui-lipan's text widgets; caret rectangle reporting; commits into panes.
- Dead keys, AltGr, non-Latin layouts, recorded as fixtures per platform.
- A real input method end to end: fcitx5 with Mozc on Wayland, recorded as a fixture
  (`linux-wayland-ja-mozc`) and captured composing in an input and in a pane.

Open:

- Key fixtures from X11, macOS and Windows (`scripts/record-key-fixtures` records Wayland); see 9.
- rozi's migration to the new `KeyEvent`: done on rozi branch `feat/desktop-api`.

## 7. rozi desktop

- A `rozi-desktop` binary: the same client, sessions, config and control API in a native window.
- Attach, detach on close, reattach; second-instance and file-open behavior; login environment when
  started without a shell.
- Replacements for terminal handoffs and for settings that assume a host terminal (theme, colors,
  doctor).
- Images and pixel mouse into panes; remote sessions with no extra native privilege.

State: built on rozi branch `feat/desktop-api` (a separate `rozi-desktop` package beside the
GPU-free CLI and server, depending on a sibling checkout of this repository until it is
published). Verified in an isolated headless sway: shared sessions, detach on close and reattach
from a window or a terminal, login environment, `--open PATH`, second-instance activation with a
launcher token and attention without one, images, pixel mouse, copy mode. Wayland activation of an
existing window needs one scoped unsafe adapter until winit offers it.

Open:

- Releases of tui-lipan (with `tui_lipan::host`), then rozi; this repository's publication.
- X11, macOS and Windows activation; a remote SSH session from the native window.
- Pane motion bugs reported on 2026-12-02 (missing right/bottom borders during resize, panes
  vanishing past the workspace edge, right-button drags hitting the pane below): fixed in
  tui-lipan 6344a60 and rozi c8186842, each with a regression test; to be confirmed by hand.

## 8. Accessibility

- Native panes can expose focused, read-only controls through AccessKit with per-pane consent.

- AccessKit (`accesskit 0.25.2` / `accesskit_winit 0.34.2`) built incrementally from tui-lipan's
  `SemanticTree` (`HostedApp::semantics()`), with zero per-frame or idle work while inactive.
- Roles, names, descriptions, values, numeric ranges, checked/selected/expanded/disabled/read-only/
  invalid/busy/modal states, focus, live regions (`SemanticLive`), and multi-line text with caret
  and selection for `Input` (masked/sensitive-safe), `TextArea`, and `Terminal` panes.
- Semantic gaps fixed upstream in tui-lipan (`Hyperlink`, `Spinner`, `ProgressBar`, `Slider`,
  `TextArea`, `BigText`, `Table` headers, `Tabs` / `DraggableTabBar` bounds, `Terminal` viewport
  text/cursor/selection); assistive actions route back as `HostEvent::SemanticAction`.
- Verified with `accesskit_consumer` snapshot/action tests across gallery archetypes (`forms`,
  `list`, `table`, `tabs`, `terminal`) and live isolated Linux AT-SPI (`at-spi-bus-launcher`,
  `at-spi2-registryd`, `gi.repository.Atspi`).

Open:

- A release of `tui-lipan` with the enriched `SemanticTree`, `HostedApp::semantics()`, and
  `HostEvent::SemanticAction`.
- Live screen reader testing with macOS VoiceOver and Windows Narrator/NVDA (milestone 9). Orca's
  [results](../docs/accessibility.md#screen-reader-results) list what is left on Linux.

## 9. Platforms and packaging

Linux (Wayland, X11), macOS, Windows: IME, scaling, GPU fallback, menus where the platform expects
them, signing and notarization, installers, updates through rozi's existing release path.

Xwayland checks covered keys, clipboard and primary selection, file drops, startup IDs, initial
scaling and OpenGL fallback. The Rozi release workflow builds and signs separate Linux desktop
packages on every release tag, from tui-lipan-desktop on crates.io.

Open: native clipboard without data control still requires a winit integration for gesture
serials and protocol dispatch. Keep the XWayland fallback on GNOME in the meantime.
Wayland, Windows and macOS report positioned drops. Trusted local native panes accept copies
of text and files under the pointer. X11 file drops have no position.

The macOS lab verified native Metal presentation on an M1, Retina scaling, idle presentation,
and Rozi pane, Kitty image, reattach, workspace motion and window lifecycle. The Windows lab
verified DX12 and WARP presentation on Intel Iris Xe at 96 DPI, idle presentation, native
`SendInput` typing and a basic key fixture, and Rozi `cmd.exe` pane, Kitty image, reattach,
workspace motion and window lifecycle. See the [platform checklists](../docs/platforms.md) for
the live checks and the remaining hands-on input, clipboard/drop, screen-reader, desktop
integration and packaging work.

The desktop supports themed macOS and Windows title bars and custom application icons. Live
window titles were checked under Wayland and Xwayland, and the themed macOS content was checked
on Metal in dark and light themes. Native title-bar controls and icons still need the hands-on
checks in the [platform checklists](../docs/platforms.md).

The macOS host can deliver document-open requests to bundled apps. In-app updates for native
macOS and Windows installs remain open.

## 10. Native motion

- Overlay surface splitting in tui-lipan behind `HostProfile::max_surfaces`, sub-cell pixel
  `origin` for moving overlays/toasts, host-composited GPU opacity fades, and compositable
  per-cell background `Dim`/`Tint` backdrop transforms with zero cell conversions during motion
  (`dev/design/surfaces.md`): done.
- Pixel scrolling on clipped surfaces for `ScrollView`, `List`, `DocumentView`, and `TextArea`
  with smooth cell-boundary settle and zero cell conversions during sub-cell motion: done.
- Animated terminal panes (`Animated::position_transition` / `size_transition`): surface motion
  with physical-pixel `origin`/`clip`, zero cell conversions during motion, and deferred PTY
  `on_resize` until motion settles (`animated_panes` gallery example): done.
- Terminal pane scrollback pixel scrolling on clipped surfaces with live output while scrolled,
  zero cell conversions during sub-row motion, and cell-boundary settle: done.
- Window translucency (`DesktopOptions::background_opacity`, Wayland/composited X11) with opaque
  linear-corrected text and unchanged idle cost: done.
- Opt-in host-drawn rounded clips and soft drop shadows for overlay surfaces (`OverlayChrome` /
  `Theme::overlay_chrome`, off by default, terminal output unchanged): done.
- Multiple native OS windows (Model 1: one `HostedApp` per window) via host-neutral
  `HostServices::{open_window, focus_window, close_window}`, shared `GpuContext` + per-window
  `WindowTarget` + shared per-scale glyph atlas, per-window idle zero wakeups, and command-based
  detach/re-attach (`multi_window` gallery example): done.
- Live window font changes and window-local zoom via the host font service. Cell geometry updates
  precede the next frame and preserve the window's pixel dimensions. Rozi exposes this in
  `[desktop.font]` and its desktop command bindings: done.

## Not planned

- A pixel layout engine or a second set of widgets.
- A generic host for arbitrary TUI programs, or a new terminal parser.
- Per-pane zoom: it needs a cell size per surface, its own PTY grid and rules for shared sessions.

## Open decisions

| Decision | Default until decided |
| --- | --- |
| Name | `tui-lipan-desktop`, a working name |
| License | MPL-2.0, like tui-lipan and rozi; `COMMERCIAL.md` not copied |
| Remote and publishing | None; `publish = false` |
| Where `rozi-desktop` lives | rozi's repository, as its own package, so server and SSH installs stay free of GPU dependencies |
| winit version | 0.30 until 0.31 is stable and AccessKit's adapter supports it |
| Text stack | cosmic-text with our own atlas and passes; revisit at gate A |
| Minimum GPU | wgpu's downlevel limits; a software fallback is decided in milestone 9 |
| Default font | None bundled; system monospace, then the platform default |

## Risks

| Risk | Response |
| --- | --- |
| Text looks worse than Ghostty | Gate A comes before any upstream change |
| Runner refactor breaks the terminal frontend | Behavior-preserving steps, byte-identical output, benches |
| Backdrop effects resist surface splitting | One surface stays valid; split only what nothing above reads |
| Side table drifts from its cells | One owner for cell moves; partial repaint must equal full |
| Nobody wants it | Gate B asks for a reason to switch, with real users, before 5 to 10 |
| Three platforms, one maintainer | Linux first; a platform ships only when its checklist passes |
