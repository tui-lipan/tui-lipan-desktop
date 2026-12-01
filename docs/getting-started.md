# Getting started

Run the renderer demo in a native window.

```sh
cargo run --example render_demo
```

Type in the input, click **Animate**, and scroll through the specimens. Resize the window to
change the cell grid. Press `Esc` or close the window to exit.

Pass `--light` for the light theme, or `--terminal` to run the same demo in your terminal.

Write a PNG without opening a window. This example uses 80 columns, 36 rows and a 16 logical
pixel font at 1.25× scale.

```sh
cargo run --example render_demo -- --offscreen demo.png --grid 80x36 \
  --font-family "JetBrainsMono Nerd Font" --font-size 16 --scale 1.25
```

Use `--help` for the complete list of options.
