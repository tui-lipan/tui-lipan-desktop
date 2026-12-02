# Platforms

Supported operating systems, display servers and native window services.

## Window services

| Service | Linux (Wayland / X11) | macOS | Windows |
| --- | --- | --- | --- |
| Title, pointer shapes, hidden pointer | Supported | Supported | Supported |
| IME enable and caret rectangle | Supported (X11 uses position only) | Supported | Supported |
| Attention request (bell) | `xdg_activation_v1` on Wayland; `WM_HINTS` on X11 (cleared on focus) | Dock bounce | Taskbar flash |
| Launcher activation | Wayland activation token or X11 startup ID; the window manager decides focus | Build checked | Build checked |
| System color scheme and live changes | XDG Desktop Portal (`org.freedesktop.appearance`) | Supported | Supported |
| Window chrome theme override | Wayland CSD / X11 `_GTK_THEME_VARIANT` | Supported | Supported |
| Scale changes and display moves | Supported | Supported | Supported |
| Clipboard (text, image, file list) | Wayland (`data-control`) and X11 | Supported | Supported |
| Primary selection | Wayland (`data-control` v2+) and X11 | Unsupported | Unsupported |
| Drag and drop (files) | X11 only (Wayland unsupported) | Supported | Supported |
| Drag and drop (text) | Unsupported | Unsupported | Unsupported |
| Open URL | `xdg-open` (no shell) | `/usr/bin/open` (no shell) | `ShellExecuteExW` (no shell) |
| Desktop notifications | Freedesktop D-Bus (`org.freedesktop.Notifications`) | `UNUserNotificationCenter` (app bundle required) | Windows Toast (`ToastNotificationManager`) |

Wayland clipboard access currently requires a compositor exposing `zwlr_data_control_manager_v1`
or `ext_data_control_manager_v1` (such as wlroots compositors and KWin); compositors without it
fall back to X11 when available. That includes GNOME sessions without data control. The
[Wayland clipboard design](../dev/design/wayland-clipboard.md) describes the native fallback
experiment and the upstream integration it needs.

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

The gallery's first-frame metric over five new debug processes
was 122.4 ms median (119.8–244.8 ms). Load1 was 0.62 at the start and 0.65 at the end, with no
builds running. The compositor and OS caches were reused between launches.

## macOS verification checklist

- [ ] Launch from Finder as an app bundle. Test first and second launch, focus and Dock attention,
  file-open, close and reattach. Check the bundle ID and application menu.
- [ ] Check Cmd shortcuts, Option text, dead keys, a non-Latin layout, and IME preedit and commit.
  Record winit key fixtures on macOS.
- [ ] Read and write text, images and file lists. Drop files from Finder and verify the paths.
- [ ] Move between a Retina and non-Retina monitor. Check fonts, click positions and the IME caret.
- [ ] Check natural scrolling, appearance changes, VoiceOver and notifications from the bundle.
- [ ] Verify a Metal adapter, startup after a fresh install, signing, notarization and update.

## Windows verification checklist

- [ ] Launch from Explorer. Test first and second launch, focus and taskbar attention, file-open,
  close and reattach. Check application identity and the shortcut.
- [ ] Check AltGr, dead keys, a non-Latin layout, and IME preedit and commit. Record winit key
  fixtures on Windows.
- [ ] Read and write text, images and file lists. Drop files from Explorer and verify the paths.
- [ ] Move between monitors with different DPI settings. Check fonts, clicks and the IME caret.
- [ ] Check light and dark appearance, Narrator or NVDA, notifications and taskbar integration.
- [ ] Check DX12 and the WARP software adapter. Verify installer signing, clean install and update.
