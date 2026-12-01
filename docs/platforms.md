# Platforms

Supported operating systems, display servers and native window services.

## Window services

| Service | Linux (Wayland / X11) | macOS | Windows |
| --- | --- | --- | --- |
| Title, pointer shapes, hidden pointer | Supported | Supported | Supported |
| IME enable and caret rectangle | Supported (X11 uses position only) | Supported | Supported |
| Attention request (bell) | `xdg_activation_v1` on Wayland; `WM_HINTS` on X11 (cleared on focus) | Dock bounce | Taskbar flash |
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
fall back to X11 when available.

## Linux Vulkan startup

An installed Vulkan ICD for hardware that is not present in the machine slows startup for every
Vulkan program while the loader probes and unloads it (for example, an unused vendor driver
spawning a kernel-module helper on every scan). To check whether this affects your system, time
`vulkaninfo --summary`; on healthy drivers it finishes in tens of milliseconds rather than hundreds
of milliseconds or seconds. Removing the unused Vulkan driver package, or restricting the loader
with its own environment variables (`VK_DRIVER_FILES` or `VK_LOADER_DRIVERS_DISABLE`), eliminates
the delay.

GPU requirements and packaging are not finalized yet.
