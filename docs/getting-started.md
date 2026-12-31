# Getting started

## Run a tui-lipan app in a native window

Call `tui_lipan_desktop::run` (or `run_with_props`) with your `tui_lipan::App`, root `Component`,
and `DesktopOptions`. Construct the options with `DesktopOptions::default()`, then apply builders
or assign public fields.

```rust,no_run
use tui_lipan::prelude::*;
use tui_lipan_desktop::{DesktopOptions, run};

fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let options = DesktopOptions::default()
        .with_title("My app")
        .with_cells(100, 32)
        .with_window_padding(12, 8);
    run(App::new(), MyApp, options)?;
    Ok(())
}
```

To remember the launch window's size and position, pass a file in an existing private state
directory to `DesktopOptions::with_window_geometry_file(path)`. The first launch uses the
configured size. Closing a maximized or fullscreen window saves its last normal bounds.
On Wayland the compositor chooses the position and may override the size.

Use `DesktopOptions::with_window_padding(horizontal, vertical)` (or `window_padding`) to add
logical-pixel padding around the cell grid, filled with the frame background; initial cell-sized
windows (`with_cells`) expand to include the padding. Use `with_background_opacity` to make the
default window background translucent, and `with_translucent_cells` (or `translucent_cells`) to
choose which other cell backgrounds it reaches (see [graphics](graphics.md#window-translucency)). Apps can also update background opacity,
window padding, and fullscreen state at runtime through `tui_lipan::host::HostHandle`
(`set_background_opacity`, `set_window_padding`, `set_fullscreen`).

Use `render_offscreen` / `render_offscreen_with_props` to render a component's first frame to PNG
bytes without opening a window. `OffscreenOptions` takes the same `background_opacity` and
`translucent_cells` as a window, and the PNG keeps the alpha.

For proportional text and pixel-sized shapes, see [native rendering](graphics.md#native-application-panes).

## Run any tui-lipan example (gallery)

The `gallery` launcher compiles and runs unmodified examples and reads their assets from a local
`tui-lipan` checkout. Choose the checkout with `--tui-lipan <dir>`, `TUI_LIPAN_DIR`, or a patch in
`.cargo/config.toml`. The launcher also looks for `../tui-lipan`.

```sh
cargo run -p tui-lipan-desktop --example gallery -- --list
cargo run -p tui-lipan-desktop --features native-render --example gallery -- todo
cargo run -p tui-lipan-desktop --example gallery -- widget_gallery --theme dark --font-size 16
```

Pass `--terminal` to run the same example in your terminal for side-by-side comparison. Use `--help`
for all flags (`--font-family`, `--font-size`, `--grid`, `--theme`, `--release`).

## Capturing a running window

`DesktopOptions::default()` reads no environment variables and writes no files. To capture a
running window's GPU surface to PNG, opt in via `DesktopOptions::with_capture` (or call
`CaptureOptions::from_env()`, as `gallery` does):

```sh
cargo run -p tui-lipan-desktop --example gallery -- \
  --capture captures/shot.png --capture-delay 200 --capture-exit todo
```

When using `CaptureOptions::from_env()` (or `gallery`), these variables are supported:

- `TUI_LIPAN_DESKTOP_CAPTURE`: output PNG path.
- `TUI_LIPAN_DESKTOP_CAPTURE_DELAY_MS`: optional settle delay after the first presented frame
  (reset on resize or scale change, useful on tiling or wlroots compositors).
- `TUI_LIPAN_DESKTOP_CAPTURE_EXIT=1`: exit cleanly after writing the PNG.

To smoke-test every runnable `tui-lipan` example in an isolated headless `sway` compositor:

```sh
scripts/test-gallery
```

## Tracing a key press to the display

`DesktopOptions::with_metrics(path)` (`--metrics <path>` in `gallery`) appends one line per presented
frame, and follows key presses to the display. A `key` line belongs to the first new frame after the
press; its times are microseconds since the press reached the window:

| Field | The time when |
| --- | --- |
| `update_us`, `handled_us` | the app's update began, and ended |
| `draw_us` | the window was told to redraw |
| `painted_us`, `scene_us` | the cells were painted, and ready for the GPU |
| `drawn_us` | the frame's GPU commands were submitted |
| `acquired_us`, `submitted_us` | a window texture was available, and the copy into it submitted |
| `queued_us` | the frame was queued for display |

`queued_us` is input to submit, not to visible. Once the compositor has shown the frame, a `visible`
line with the same `window` and `frame` adds `visible_us`. Its `evidence` says what that time rests on:
`vsync`, `hw-clock` and `hw-completion` come from the display hardware, and `none` is the
compositor's own estimate. `shown_in` is a later frame if that one replaced the key's.

- Only Wayland compositors with `wp_presentation` report visible frames. Elsewhere the `key` line
  ends in `visible=unmeasured`.
- With `updates` above 1, the frame may show something other than the key, such as a pane's output.
- The time before the window gets the key, and the panel's own response, are never included.
