# Clipboard on Wayland without data control

Rozi currently tries data control first and falls back to X11 when available. GNOME can expose
the standard `wl_data_device_manager` on a native Wayland session. It sends selection offers to
the client that has keyboard focus. A separate Wayland connection has no focused surface and
cannot read those offers. Winit's connection is the one GNOME knows owns the focused surface.
[Wayland data-device protocol](https://wayland.freedesktop.org/docs/html/apa.html#protocol-spec-wl_data_device)
[Mutter data device](https://raw.githubusercontent.com/GNOME/mutter/main/src/wayland/meta-wayland-data-device.c)

For a native fallback, bind the data device to the seat on winit's existing connection. Use the
scoped foreign-display wrapper already used by the activation adapter and keep the winit window
and its display handle alive for the lifetime of the clipboard subscriptions. Use the existing
clipboard request and reply API, payload limits and deadlines. Drain the adapter's own queue
as part of host dispatch, and move pipe transfers and encoding off the event thread. Keep offers
only while the seat has keyboard focus. Retain each local source until the compositor cancels
it. Data control remains the first choice where advertised.

Writing requires the serial of the input event that triggered the copy. Winit 0.30 exposes
neither this serial nor its per-seat protocol objects through its public API. The first
experiment would bind a separate keyboard and pointer for that seat on the same connection
and check that the compositor sends serials usable for the application's gesture. Verify the
serial and focus state before dispatching the corresponding app event. Clear that state on
focus loss. If serial delivery cannot be aligned with winit's events, the write path needs an
upstream winit hook. A serial-less background write cannot be promised through this protocol.
[Winit Wayland API](https://github.com/rust-windowing/winit/blob/v0.30.13/src/platform/wayland.rs)
[Wayland selection request](https://wayland.freedesktop.org/docs/html/apa.html#protocol-spec-wl_data_device-set_selection)

Primary selection is a separate capability advertised as `zwp_primary_selection_device_manager_v1`.
Probe it independently. The native fallback should report the existing unavailable outcome when the
required selection is missing or there is no eligible gesture. Tests should use native Wayland
peers with `DISPLAY` unset and data control disabled, exercise focused copy and paste in both
directions, cancel transfers on shutdown and verify the host stops waking when idle. Live GNOME
verification needs a Mutter session.
[Primary-selection protocol](https://raw.githubusercontent.com/wayland-mirror/wayland-protocols/main/unstable/primary-selection/primary-selection-unstable-v1.xml)

## Proof and current limit

Mutter and Weston were unavailable on the test machine. A headless Sway instance
used a security-context socket. The proof checked that its winit connection
advertised neither data-control protocol. Xwayland was disabled.
[Sway's security-context filter](https://raw.githubusercontent.com/swaywm/sway/master/sway/server.c)

The foreground window's mirrored keyboard and pointer both received real
compositor serials. With the proof waking every 30 ms, an independent native
Wayland reader got the payload written for each gesture. With normal idle event
waiting, the paste reader timed out after the keyboard copy. Winit's queue did
not produce an app event for the foreign queue's data-source send. The proof
could drain that send only when its timer woke the app.

Mirroring input also leaves an ordering and identity problem. Winit 0.30's
Wayland keyboard callback uses a shared device ID, and the callback omits its
protocol serial and originating seat. The desktop host batches window events
before flushing app service requests. Picking the most recent mirrored serial
cannot prove that it belongs to the event that caused a particular copy.
[Winit's Wayland keyboard handling](https://github.com/rust-windowing/winit/blob/v0.30.13/src/platform_impl/linux/wayland/seat/keyboard/mod.rs)

The production fallback remains XWayland. Native fallback work is open until
the host can tie requests to the actual input serial and seat, and drain a
Wayland queue without polling while idle. Primary selection still needs its own
proof after the clipboard path works.
