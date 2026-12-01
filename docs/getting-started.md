# Getting started

## Run a tui-lipan app in a native window

Call `tui_lipan_desktop::run` (or `run_with_props`) with your `tui_lipan::App`, root `Component`,
and `DesktopOptions`:

```rust,no_run
use tui_lipan::prelude::*;
use tui_lipan_desktop::{DesktopOptions, run};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let options = DesktopOptions::default()
        .with_title("My app")
        .with_cells(100, 32);
    run(App::new(), MyApp, options)?;
    Ok(())
}
```

Use `render_offscreen` / `render_offscreen_with_props` to render a component's first frame to PNG
bytes without opening a window.

## Run any tui-lipan example (gallery)

The `gallery` launcher compiles and runs unmodified examples from a local `tui-lipan` checkout
(`--tui-lipan <dir>`, `TUI_LIPAN_DIR`, `.cargo/config.toml` patch, or `../tui-lipan`):

```sh
cargo run -p tui-lipan-desktop --example gallery -- --list
cargo run -p tui-lipan-desktop --example gallery -- todo
cargo run -p tui-lipan-desktop --example gallery -- widget_gallery --theme dark --font-size 16
```

Pass `--terminal` to run the same example in your terminal for side-by-side comparison. Use `--help`
for all flags (`--font-family`, `--font-size`, `--grid`, `--theme`, `--release`).

## Capturing a running window

Any application using `tui_lipan_desktop::run` can save its rendered GPU surface to PNG via
`DesktopOptions::with_capture` or environment variables:

```sh
TUI_LIPAN_DESKTOP_CAPTURE=captures/shot.png \
TUI_LIPAN_DESKTOP_CAPTURE_DELAY_MS=200 \
TUI_LIPAN_DESKTOP_CAPTURE_EXIT=1 \
  cargo run -p tui-lipan-desktop --example gallery -- todo
```

- `TUI_LIPAN_DESKTOP_CAPTURE`: output PNG path.
- `TUI_LIPAN_DESKTOP_CAPTURE_DELAY_MS`: optional settle delay after the first presented frame
  (reset on resize or scale change, useful on tiling or wlroots compositors).
- `TUI_LIPAN_DESKTOP_CAPTURE_EXIT=1`: exit cleanly after writing the PNG.
