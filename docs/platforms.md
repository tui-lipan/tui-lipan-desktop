# Platforms

Supported operating systems, display servers and native window services.

## Window services

| Service | Linux (Wayland / X11) | macOS | Windows |
| --- | --- | --- | --- |
| Title, pointer shapes, hidden pointer | Supported | Supported | Supported |
| IME enable and caret rectangle | Supported (X11 uses position only) | Supported | Supported |
| Attention request (bell) | `xdg_activation_v1` on Wayland; `WM_HINTS` on X11 (cleared on focus) | Dock bounce | Taskbar flash |
| Launcher activation | Wayland activation token or X11 startup ID; the window manager decides focus | Rozi second launch checked in the desktop session. Finder pending. | Rozi second launch checked in the desktop session. Explorer pending. |
| Open a window at the pointer (`WindowRequest::at_pointer`) | Unsupported | Supported | Supported |
| Focus another window (`focus_window`) | Wayland: a token from the focused window, else an attention request; X11: supported | Supported | Supported |
| System color scheme and live changes | XDG Desktop Portal (`org.freedesktop.appearance`) | Supported | Supported |
| Window chrome | Light or dark Wayland client-side decorations. The compositor or window manager draws server-side decorations. | Themed title bar with native controls, or the system title bar | Windows 11 caption and text colors adapt to the app background |
| App icon | X11 window icon. Wayland uses the app ID and desktop entry. | Dock | Title bar and taskbar |
| Scale changes and display moves | Supported | Supported | Supported |
| Clipboard (text, image, file list) | Wayland (`data-control`) and X11 | Supported | Supported |
| Primary selection | Wayland (`data-control` v2+) and X11 | Unsupported | Unsupported |
| Drag and drop (files) | Supported | Supported | Supported |
| Drag and drop (text) | Wayland | Supported | Supported |
| Dragging out of a window | Wayland | Supported, with data sent ahead | Supported, with data sent ahead |
| Open URL | `xdg-open` (no shell) | `/usr/bin/open` (no shell) | `ShellExecuteExW` (no shell) |
| Desktop notifications | Freedesktop D-Bus (`org.freedesktop.Notifications`) | `UNUserNotificationCenter` (app bundle required) | Windows Toast (`ToastNotificationManager`) |
| Clicking a notification brings its window forward | With servers that support actions. On Wayland, the window takes focus only if the server sends an activation token. | Supported | While the app runs, also from Notification Center |

On Windows, notifications are shown under the app ID (`with_app_id`), or else the executable's
name. Windows shows no toasts for an ID nothing registered, so the app registers it, with the
window title as its display name, under `HKCU\Software\Classes\AppUserModelId` before its first
notification.

Wayland clipboard access currently requires a compositor exposing `zwlr_data_control_manager_v1`
or `ext_data_control_manager_v1` (such as wlroots compositors and KWin); compositors without it
fall back to X11 when available. That includes GNOME sessions without data control. The
[Wayland clipboard design](../dev/design/wayland-clipboard.md) describes the native fallback
experiment and the upstream integration it needs.

## Title bar and app icon

`DesktopOptions::with_macos_titlebar(MacosTitlebar::Themed)` uses the frame background in the
macOS title bar. The title, traffic lights, dragging, and double-click action remain native. Use
`MacosTitlebar::Native` for the system title bar. On Windows 11 the caption color tracks the frame
background. On Wayland, the host selects light or dark for the decorations winit draws.

Use `DesktopOptions::with_icon` with `WindowIcon::from_path` or `WindowIcon::from_png`. Images must
be PNG files up to 1024 × 1024 pixels and 8 MiB. On Windows, `WindowIcon::from_resource` uses an
icon embedded in the executable instead, drawn from its own image at each size. On Wayland, set `with_app_id` to match the
installed desktop entry and its `Icon=` field. Winit 0.30 does not publish runtime toplevel icons
on Wayland.

## Linux rendering and X11

The renderer tries Vulkan first, then OpenGL when no Vulkan adapter can draw the window.
Mesa can provide OpenGL in software through llvmpipe. The window logs the selected backend,
adapter, driver and software status to stderr. `WGPU_BACKEND` limits the backend choices when set.

An installed Vulkan ICD for absent hardware can slow startup while the loader probes and unloads
it. For example, an unused vendor driver may spawn a kernel-module helper on every scan.
To check whether this affects your system, time
`vulkaninfo --summary`; on healthy drivers it finishes in tens of milliseconds rather than hundreds
of milliseconds or seconds. Removing the unused Vulkan driver package, or restricting the loader
with its own environment variables (`VK_DRIVER_FILES` or `VK_LOADER_DRIVERS_DISABLE`), eliminates
the delay.

Use `DesktopOptions::with_app_id` to match the ID of an installed desktop file on Wayland and
the X11 window class. Set `StartupNotify=true` in the desktop file to request launch
notification. X11 startup IDs carry a server timestamp that the host sends with the existing
window's focus request. The host asks for attention if the window manager does not grant focus.

Xwayland was checked in isolated headless Sway. The gallery and Rozi presented with Vulkan
disabled and llvmpipe selected. The test read and wrote the clipboard and primary selection,
received a dropped file, recorded X11 keys, checked 1.0 and 1.5 initial scaling and focused
an existing Rozi window with a startup ID. Live Xorg and monitor moves remain open.

The Wayland and Xwayland windows both followed Rozi's title template on OSC 2 output, an
empty workspace and reselecting the original workspace. The X11 window published the custom PNG
as `_NET_WM_ICON`. The Wayland window published the configured app ID.

The gallery's first-frame metric over five new debug processes
was 122.4 ms median (119.8–244.8 ms). Load1 was 0.62 at the start and 0.65 at the end, with no
builds running. The compositor and OS caches were reused between launches.

## macOS verification checklist

Live checks used an Apple M1 MacBook Air running macOS 27.2.1 (26B131) with its built-in Retina
display. The gallery presented an 80×28 grid at scale 2 (1520×1036 physical pixels).

- [x] Run the gallery and Rozi in the desktop session on Metal. A static window presented one
  frame and presented no more during a 10-second observation.
- [x] Run zsh in a Rozi pane, send a command through the control CLI, switch workspaces and show a
  Kitty image. Close and reattach. The default second launch forwarded to the primary instance.
  `second_instance = "new-window"` opened two distinct native windows.
- [x] Run the themed title bar build on Metal. A live Rozi theme change recolored the reserved
  title-bar background and grid together in the app capture.
- [ ] Inspect native title text, traffic lights, rounded corners, dragging and double-click
  behavior in themed and system modes. Verify the Dock icon override. Screen Recording permission
  was unavailable to the remote capture job.
- [ ] Launch from Finder as an app bundle. Check the bundle ID, application menu, Dock attention,
  file-open and focus from Finder.
- [ ] Check Cmd shortcuts, Option text, dead keys, a non-Latin layout, and IME preedit and commit.
  Record winit key fixtures on macOS. The remote lab lacked permission to post synthetic key events.
- [ ] Read and write text, images and file lists. Drop files from Finder and verify the paths.
- [ ] Move between a Retina and non-Retina monitor. Check fonts, click positions and the IME caret.
- [ ] Check natural scrolling, appearance changes, VoiceOver and notifications from the bundle.
- [ ] Verify startup after a fresh install, signing, notarization and update.

## Windows verification checklist

Live checks used Windows 11 Home build 26200.9974 on an Intel Core i5-1135G7 with Intel Iris Xe
Graphics at 96 DPI (scale 1). The gallery presented an 80×28 grid (720×532 content pixels; 736×571
OS window capture).

- [x] Run the gallery and Rozi in the interactive desktop session on DX12 (`Intel(R) Iris(R) Xe
  Graphics`) and verify the WARP software adapter (`Microsoft Basic Render Driver`). A static
  window presented one frame and presented no more during a 10-second observation.
- [x] Run `cmd.exe` in a Rozi pane, send commands through the control CLI and native `SendInput`,
  switch workspaces and show a Kitty image. Close and reattach. The default second launch
  forwarded to the primary instance. `second_instance = "new-window"` opened two distinct native
  windows.
- [ ] Verify the themed caption, live window title and custom icon in the Windows 11 desktop.
  The Windows target passed cross-checks while the Windows lab was offline.
- [ ] Launch from Explorer and the installed shortcut. Check application identity, taskbar
  attention, file-open and focus from Explorer.
- [ ] Check AltGr, dead keys, a non-Latin layout, and IME preedit and commit. A basic `SendInput`
  key fixture (`windows-basic.jsonl`) was recorded on Windows; layout and IME fixtures remain open.
- [ ] Read and write text, images and file lists. Drop files from Explorer and verify the paths.
- [ ] Move between monitors with different DPI settings. Check fonts, clicks and the IME caret.
- [ ] Check light and dark appearance, Narrator or NVDA, notifications and taskbar integration.
- [ ] Verify installer signing, clean install and update.
