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

For text and rendering, use `scripts/ghostty-reference`: Ghostty in a headless sway of its own, with
nothing on the user's desktop. It writes the grid's physical pixels and a JSON file with what was run.
It first has Ghostty draw a checkerboard and compares every pixel, so a wrong grid, cell size or
origin, or a resampled frame, is an error and not a subtly wrong picture.

```bash
scripts/ghostty-reference --font "JetBrainsMono Nerd Font" --points 9 --grid 80x36 --scale 1.25 \
  --fg e5e5e5 --bg 000000 --output captures/ghostty.png \
  -- cargo run -p tui-lipan-desktop --example gallery -- --terminal todo
cargo run -p tui-lipan-desktop --example gallery -- --grid 80x36 \
  --font-family "JetBrainsMono Nerd Font" --font-size 12 --theme dark \
  --capture captures/ours.png --capture-delay 200 --capture-exit todo
scripts/compare-captures captures/ghostty.png captures/ours.png --cell 9x20 \
  --region body=1,8,28,1 --prefix captures/compare --sheet captures/sheet.png
```

- It needs Ghostty, sway, grim, `unshare` with unprivileged user namespaces, and Python with Pillow
  and numpy. The command may exit or keep running; it is captured when the screen has not changed for
  `--wait` seconds, so a blinking or moving screen never settles.
- `--font-size` is in logical pixels: points times 4/3. The colors above are the demo's dark theme;
  `--light` is `--fg 252d36 --bg f7f5f0`. The default palette is xterm's, as `Palette::default()`.
- Windows smaller than GTK's minimum fail (30x6 cells at 9pt does).
- Expected differences from Ghostty, each traced: body text, CJK and combining marks at most 5 levels;
  emoji edges (Ghostty darkens them, taking premultiplied colors as linear); antialiased text under a
  block cursor (it corrects for the cell's background instead of the cursor); slopes and diagonals (it
  samples coarser); rounded corners (ours are circles); half blocks in odd cells and dashes.

For windows on the real desktop, use the global `ghostty-window-lab` skill (Hyprland); read it before
launching. Its helper is in that skill's own `scripts/` directory, whatever path its examples show.
Launch on an empty workspace with `--workspace`, and close with the helper. A physical capture needs
that workspace visible, so ask before visiting it.

For a deterministic image of the application's cells, without any host's pixels, set
`TUI_LIPAN_SNAPSHOT` (see `tui-lipan-visual`). It proves content, not text quality.

## Native window

Capture any `tui-lipan` example through `gallery` (which opts in via `CaptureOptions::from_env()`)
or in an app using `DesktopOptions::with_capture`:

```bash
cargo run -p tui-lipan-desktop --example gallery -- --grid 80x36 \
  --font-family "JetBrainsMono Nerd Font" --font-size 16 --theme dark \
  --capture captures/todo.png --capture-delay 200 --capture-exit todo
```

`DesktopOptions::default()` reads no environment variables; pass `--capture` / `--capture-delay` /
`--capture-exit` to `gallery`, or opt in explicitly with `CaptureOptions::from_env()` in a binary.

Add `--theme light` for the light theme. Run the same example in Ghostty with `--terminal` or
`scripts/ghostty-reference`. Unset `NO_COLOR` for a terminal run if it is inherited.

For headless offscreen renders without opening a window, call `tui_lipan_desktop::render_offscreen`
(which renders a `HostedApp`'s initial frame through `Renderer::offscreen` and `Pixels::to_png`).
`Renderer::pixels` also reads what a window's renderer last drew. Adapters differ by at most 1 per
channel (lavapipe against RADV).

## Reference scenes

`crates/render/tests/references/` holds lavapipe's images. After an intended change, rewrite them
with `UPDATE_REFERENCES=1 cargo test -p tui-lipan-desktop-render --test references` and look at
every one. Rewriting needs a software adapter (Arch: `vulkan-swrast`, Debian:
`mesa-vulkan-drivers`). Without root, unpack that package anywhere, write an ICD file whose
`library_path` is the absolute path of its `libvulkan_lvp.so`, and set `VK_DRIVER_FILES` to it.

## Presenting without a desktop

A headless sway shows real windows without touching the user's: an own `XDG_RUNTIME_DIR` and
`XDG_CONFIG_HOME`, `WAYLAND_DISPLAY`, `DISPLAY` and `SWAYSOCK` unset, `WLR_BACKENDS=headless`,
`WLR_LIBINPUT_NO_DEVICES=1`. Launch `cargo run -p tui-lipan-desktop --example gallery -- ...` (or
your native binary) with that compositor's `XDG_RUNTIME_DIR` and `WAYLAND_DISPLAY`. Use the default
GPU selection there. A headless Sway output using pixman can reject Vulkan window surfaces.

- Keep that runtime directory short: sway's IPC socket (`sway-ipc.<uid>.<pid>.sock`) must fit in
  108 bytes, or sway logs "Socket path won't fit" and clients cannot connect.
- `default_border none` and `output HEADLESS-1 mode --custom <grid pixels>` give the window exactly
  the grid; a tiled window otherwise fills the output and the grid grows.
- Type keys with `wtype -s 300 <key> -s 700` run in the compositor's environment. Without the
  trailing sleep the virtual keyboard leaves before the release and the app sees no key.
- For Ghostty, keys must arrive before `--wait` elapses, and moving content must stop (`Space`
  pauses the `image` example's GIF): run the program under a small pty wrapper that writes the keys
  after a delay.

### With an input method

fcitx5 with Mozc composes in the same kind of sway, with the environment and profile of
`scripts/record-key-fixtures` (`environment`, `fcitx5_profile`; `Ctrl+Space` switches to Mozc). Run
`fcitx5 --disable=all --enable=wayland,waylandim,mozc,imselector,keyboard`, then `inject-keys`
(`crates/window/examples`, built with `--features key-fixtures`), and only then the window: sway
never enables a text input made while its window has the focus, and with
`WLR_LIBINPUT_NO_DEVICES=1` the seat has no keyboard until the virtual one comes. Take `grim -o`
shots at fixed delays while the keys are typed. The gallery's binaries are in
`target/desktop-gallery-target/debug/<example>`, with the gallery's options as `TUI_LIPAN_GALLERY_*`
variables. `inputs` (Tab focuses the first input) and `terminal_filetree_devtools` (Tab twice for
the pane; set `SHELL=/bin/sh` and start it in a scratch directory) show an input and a pane.

### With a screen reader

Orca runs in the same kind of sway, without installing it or touching the session. Unpack the
distribution's `orca`, `speech-dispatcher`, `libspeechd`, `liblouis`, `libwnck3`, `dotconf`,
`python-dasbus`, `python-psutil` and `python-setproctitle` packages into one directory. Then use
`bwrap` with `--unshare-pid --unshare-net --clearenv`, a read-only overlay of that directory on
`/usr`, no `/dev/snd`, private home and runtime directories, and `dbus-run-session` inside.

- Compile Orca's GSettings schema with the system's into a private `GSETTINGS_SCHEMA_DIR`.
- `orca --debug-file` logs every utterance as `SPEECH OUTPUT`. To hear punctuation as a user does,
  give speech-dispatcher an output module that logs the text it is asked to speak.
- Sway has no `org.freedesktop.a11y.Manager`, so Orca gets no keys. Own that name on the private
  bus, emit `KeyboardMonitor.KeyEvent` for each key, and type the same key with `wtype`. Withhold
  the keys Orca grabs, such as the keypad. Keep one `wtype -s` running so the seat has a keyboard.
- Flat review: keypad 7, 8, 9. Say All: keypad plus. Object navigation: `Insert+Ctrl+arrows`.

At a fractional scale, place the window at 0,0 on an output whose logical size is an integer
(2000x1500 at 1.25, 2004x1500 at 1.5), grab the whole output with `grim -o`, and crop. Anywhere else
the compositor or `grim -g` resamples by a pixel, for Ghostty too, and text looks soft. An aligned
window is byte-identical to `Renderer::pixels()`.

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

## Remote macOS

Start the app in a one-shot LaunchAgent in `gui/$(id -u)`. Keep its plist, working directory,
stdout and stderr in the lab, and remove the job with `launchctl bootout` when it exits.

Find the owned window by its process ID with `CGWindowListCopyWindowInfo`. Use
`screencapture -x -o -l <window-id>` to capture that window. If macOS denies Screen Recording
permission, use the app's opt-in capture and report that the image contains the rendered content.
Use `CGPreflightPostEventAccess` to check permission before posting synthetic keys. In a Rozi pane,
set a neutral prompt and clear the screen and scrollback before drawing the sample so the hostname
stays out of the image.
