# Windows and input

## Event loop

- The host owns the loop; the runtime never blocks. See
  [dev/design/runner.md](../../dev/design/runner.md).
- Wait for events or the runtime's next deadline. Never spin or poll.
- Coalesce resizes and pointer motion to one update per frame. Never coalesce or drop keys.

## Keyboard

- Translate to tui-lipan events and keep everything the platform reports: logical and physical key,
  side of modifiers, press, repeat, release. Never encode to ANSI here; the terminal pane encodes
  for its own child's modes.
- Shortcuts are tui-lipan's decision. Do not reserve keys, except what a platform mandates (macOS
  Cmd+Q through the app menu).
- Text and keys are separate. Committed text comes from the platform; do not reconstruct it from
  key codes.

## IME

- Preedit is shown by the focused widget and never reaches a PTY. Only committed text does.
- Report the caret rectangle after every frame that moves it.
- To test with a real input method, the seat needs its keyboard before the window maps: sway never
  enters a text input made while its surface has the focus
  ([write-up](../../dev/upstream/sway-text-input-enter.md)).

## Pointer

- Report the cell plus the sub-cell position, so panes with pixel mouse modes stay exact.
- Keep pixel-precise scroll deltas until tui-lipan accumulates them.

## Host services

- Clipboard, primary selection, title, pointer shape, notifications, drag and drop, opening URLs
  and color scheme go through tui-lipan's host services. Add a missing one there.
- A service the host cannot offer is reported as unsupported, never silently ignored.
- On Linux, winit 0.30 does not report the system color scheme or `ThemeChanged`; `crates/window`
  reads and watches `org.freedesktop.portal.Settings` off-thread via `zbus` and wakes the loop
  through `Waker`.
- Clipboard and primary selection run off-thread with a per-read deadline and wake the loop via
  `Waker`. Clipboard, notification and URL workers start lazily on first use and live on `Host`
  (not per window), so owned clipboard contents survive `suspended()` / `resumed()`. `Drop` bounds
  the owner-thread join so a stalled backend cannot hang window close. On Wayland, `arboard`'s
  `wayland-data-control` backend isolates reads from the owner thread so a stalled peer cannot
  block subsequent writes or the event loop.
- Drag and drop runs through `window::dnd` (`dev/design/drag-and-drop.md`) on Wayland, Windows and
  macOS. Every file drop reaches the window API one way, `Input::DragAndDrop(DndInput::Files)`: on
  X11, where no native backend runs yet, the host gathers winit's per-file `DroppedFile` events
  into it, and ignores winit's hover and cancel events.
- URL opening validates URL structure without imposing scheme policy: Linux/macOS launch
  `xdg-open`/`/usr/bin/open` directly without a shell in their own process group with null stdio,
  reporting success after a 300 ms grace period while a detached reaper reaps the child; Windows
  calls `ShellExecuteExW` via `open` (`shellexecute-on-windows`) and reports its error.
- Desktop notifications run off-thread via `zbus` (`org.freedesktop.Notifications`) on Linux,
  `objc2-user-notifications` (`UNUserNotificationCenter`, returning `Unsupported` outside a `.app`
  bundle) on macOS, and WinRT `ToastNotificationManager` (`windows`) on Windows. On Linux,
  `GetCapabilities` is queried once per connection; untrusted body text is markup-escaped when
  `body-markup` is advertised or the capability query fails, and sent plain-sanitized otherwise.

## Native chrome

- The themed macOS title bar uses winit's transparent, full-size content view and keeps AppKit's
  title and buttons. Read the title-bar inset from AppKit, and use the same physical cell origin
  for painting, pointer input, IME placement and accessibility. Rounded-corner padding is filled
  by the frame's background.
- Apply frame background changes through the window service. macOS styles the title-bar view
  while leaving the application's system appearance observer intact. Windows 11 uses DWM caption
  colors. Wayland client-side decorations choose light or dark and server-side chrome belongs to
  the compositor.

## Lifecycle

- Closing a window is a request the application answers. Closing a rozi window detaches it.
- Handle launch without a terminal: no stdout, minimal environment, `/` as working directory.
- Handle scale changes, moves between displays, occlusion, suspend and resume, and session logout.

## Accessibility

- Build the AccessKit tree incrementally from tui-lipan's `SemanticTree` via `HostedApp::semantics()`.
  Never infer roles, text, or structure from rendered cells.
- Crate stack (decided in milestone 8): `accesskit 0.25.2` + `accesskit_winit 0.34.2` (requires
  `winit 0.30.5+`; workspace uses `winit 0.30.13`), which pulls `accesskit_unix 0.24.1` (AT-SPI
  over `zbus 5.19` / `atspi 0.29`), `accesskit_macos 0.27.2`, and `accesskit_windows 0.35.2`.
  - `crates/window` stays on `zbus 6.10` for notifications and portal color scheme rather than
    downgrading to `zbus 5` to match `accesskit_unix`; once upstream `atspi` / `accesskit_unix`
    migrate to `zbus 6`, `zbus 5` drops out automatically.
  - `deny.toml` ignores three `unmaintained` crate-consolidation advisories from `zbus 5.19`
    (`RUSTSEC-2026-0370` `zvariant`, `RUSTSEC-2026-0371` `zbus_names`, `RUSTSEC-2026-0372`
    `zvariant_derive`; merged into `zbus 6`). All licenses pass; there are zero security
    vulnerabilities. Only local session/AT-SPI bus messages are decoded, never pane output.
- Window creation order: create the `winit` window with `.with_visible(false)`, construct
  `accesskit_winit::Adapter::with_event_loop_proxy` (routing `accesskit_winit::Event` through
  `LoopEvent::AccessKit` on `EventLoop<LoopEvent>`), then call `window.set_visible(true)`. Forward
  every `WindowEvent` to `Adapter::process_event` before host input handling.
- Zero idle/inactive cost: `accesskit_unix`'s `zbus 5` stack pulls `blocking 1.7.0`, whose pool
  thread wakes every 500 ms once touched. To preserve 0 idle wakeups across all threads when
  accessibility is off, Linux watches `org.a11y.Status.IsEnabled` on our own `zbus 6` thread
  (`a11y-status-watcher`, sleeping on `zruntime` with 0 idle wakeups and exiting immediately if no
  session bus exists or `NO_AT_BRIDGE=1`) and instantiates `accesskit_winit::Adapter` lazily via
  `LoopEvent::EnableAccessibility` only when `IsEnabled == true` (replaying current window bounds
  and focus). On macOS and Windows, the adapter is created immediately while the window is hidden.
  Until `InitialTreeRequested` arrives, `WindowServices::accessibility_active()` stays `false` and
  `DesktopApp` never calls `HostedApp::semantics()`. When active, `AccessibilityTree::sync()` diffs
  against the previous snapshot and emits no `TreeUpdate` when nothing changed.
- Action requests (`ActionRequested`) translate to `tui_lipan::host::HostSemanticAction` via
  `Input::SemanticAction` -> `HostEvent::SemanticAction`, routing back into `tui-lipan` as real
  input (focus, pointer, key, text-editor/slider/terminal-selection updates).
- Platform adapters drop every property of a `TextRun` except its text, geometry and text styling. What
  a reader must hear with a line, such as a gutter marker, is a run of its own, joined with
  `previous_on_line` and `next_on_line` so positions in the line's run do not move.
- `accesskit_atspi_common` 0.21 publishes no text value and no expanded or invalid state. Test what
  a reader says with the recipe in the `desktop-capture` skill.
