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
- Drag and drop via winit 0.30 delivers file hover/cancel/drop only on X11, macOS and Windows
  (nothing on Wayland, no text drops, no coordinates). `WindowServices::drag_drop_support()`
  reports `Unsupported` on Wayland at runtime. Wayland and text drops require a `wl_data_device`
  (or winit 0.31+) integration reading offered pipes off-thread with a deadline.
- URL opening validates URL structure without imposing scheme policy: Linux/macOS launch
  `xdg-open`/`/usr/bin/open` directly without a shell in their own process group with null stdio,
  reporting success after a 300 ms grace period while a detached reaper reaps the child; Windows
  calls `ShellExecuteExW` via `open` (`shellexecute-on-windows`) and reports its error.
- Desktop notifications run off-thread via `zbus` (`org.freedesktop.Notifications`) on Linux,
  `objc2-user-notifications` (`UNUserNotificationCenter`, returning `Unsupported` outside a `.app`
  bundle) on macOS, and WinRT `ToastNotificationManager` (`windows`) on Windows. On Linux,
  `GetCapabilities` is queried once per connection; untrusted body text is markup-escaped when
  `body-markup` is advertised or the capability query fails, and sent plain-sanitized otherwise.

## Lifecycle

- Closing a window is a request the application answers. Closing a rozi window detaches it.
- Handle launch without a terminal: no stdout, minimal environment, `/` as working directory.
- Handle scale changes, moves between displays, occlusion, suspend and resume, and session logout.

## Accessibility

- Build the AccessKit tree from tui-lipan's `SemanticTree`. Never infer roles from cells.
