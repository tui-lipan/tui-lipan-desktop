---
name: desktop-capture
description: >-
  Capture what a user sees for pull requests, hand-offs and the quality gates: the Ghostty reference
  window for a tui-lipan application or rozi, and the rules for comparing it with the native window.
  Use for any visual check, before/after capture or text-quality comparison in tui-lipan-desktop. For
  headless renders of a component, use tui-lipan-visual instead.
---

# Desktop capture

Use windows you own, isolated XDG directories and neutral content. Never capture the user's windows
or sessions.

## Reference: the same app in Ghostty

Use the global `ghostty-window-lab` skill (Hyprland); read it before launching. Its helper is in that
skill's own `scripts/` directory, whatever path its examples show. Launch on an empty workspace with
`--workspace`, and close with the helper. A physical capture needs that workspace visible, so ask
before visiting it.

For a deterministic image of the application's cells, without any host's pixels, set
`TUI_LIPAN_SNAPSHOT` (see `tui-lipan-visual`). It proves content, not text quality.

## Native window

Run the renderer demo's offscreen mode for a PNG of an exact grid:

```bash
cargo run --example render_demo -- --offscreen captures/demo.png --grid 80x36 \
  --font-family "JetBrainsMono Nerd Font" --font-size 16 --scale 1.25
```

Add `--light` for the light theme. Run the same demo in Ghostty with
`target/debug/examples/render_demo --terminal` and size the terminal to the same grid.
Unset `NO_COLOR` for the terminal run if it is inherited.

`Renderer::offscreen` draws a scene, `Renderer::pixels` reads it, and `Pixels::to_png`
makes the file. `Renderer::pixels` also reads what a window's renderer last drew. Adapters differ
by at most 1 per channel (lavapipe against RADV).

## Reference scenes

`crates/render/tests/references/` holds lavapipe's images. After an intended change, rewrite them
with `UPDATE_REFERENCES=1 cargo test -p tui-lipan-desktop-render --test references` and look at
every one. Rewriting needs a software adapter (Arch: `vulkan-swrast`, Debian:
`mesa-vulkan-drivers`). Without root, unpack that package anywhere, write an ICD file whose
`library_path` is the absolute path of its `libvulkan_lvp.so`, and set `VK_DRIVER_FILES` to it.

## Presenting without a desktop

A headless sway shows real windows without touching the user's: an own `XDG_RUNTIME_DIR` and
`XDG_CONFIG_HOME`, `WAYLAND_DISPLAY`, `DISPLAY` and `SWAYSOCK` unset, `WLR_BACKENDS=headless`,
`WLR_LIBINPUT_NO_DEVICES=1`. Launch `target/debug/examples/render_demo` with that compositor's
`XDG_RUNTIME_DIR` and `WAYLAND_DISPLAY`. Get the window's rectangle from
`swaymsg -s "$socket" -t get_tree` and capture it with
`grim -g 'X,Y WIDTHxHEIGHT' captures/window.png`. Use the default GPU selection there. A headless
Sway output using pixman can reject Vulkan window surfaces.

## Built-in glyphs

Run the text crate's ignored contact-sheet test to write grayscale masks and the matching terminal
sample to `captures/`.

```bash
cargo test --locked -p tui-lipan-desktop-text sprite_contact_sheets -- --ignored
magick captures/sprite-joins-11x25.pgm captures/sprite-joins-11x25.png
```

Print `captures/sprite-joins.txt` in the reference terminal. Measure its physical cell grid and
crop the capture to the same cells before comparing. The mask sheet uses one sample size per
file. Open a nearest-neighbor 8× crop of the joins as well as the full sample.

## Comparing

- Same font file, size, grid, scale factor, theme and content. Check the grid in the application, not
  from the window size.
- Compare physical pixels. Never resample one side; crop both to the same cells.
- Capture text at 100% and an 8x nearest-neighbor crop of: body text, bold and italic, box corners
  and junctions, powerline, braille, icons, emoji, CJK, combining marks.
- Check every scale in [evaluation.md](../../../dev/design/evaluation.md), light and dark.
- Look at every image you hand over.

## Hand over

`captures/` is gitignored. Attach the files to the PR or list their absolute paths. Delete scratch
directories and windows you created.
