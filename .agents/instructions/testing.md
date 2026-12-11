# Testing

A small suite that catches real bugs beats a large one that restates the code. Fast tests keep CI
and every edit loop fast.

## What earns a test

Write a test only when you can name the bug it catches, and no existing test catches it. Adding no
test is a valid outcome; say so in the hand-off.

Test:

- Geometry: cell metrics at fractional scales, cell-to-pixel rounding, clips, occlusion.
- Atlas packing and eviction, and damage (a partial redraw equals a full one).
- Event translation: keys, layouts, modifiers, IME sequences, pointer sub-cell positions.
- Rendering of a small set of reference scenes, offscreen, against committed images made with a font
  checked into the repository. One scene per distinct drawing rule, not per widget.

Do not test:

- **tui-lipan behavior.** Widgets, layout, focus, rendering and input handling are tested upstream.
  If the framework misbehaves, fix it there with a test there.
- **Generated code, derives, constants, getters, plain wiring.**
- **The implementation restated.** Expected values are literals, not the same formula.
- **The same rule twice**, at two layers or with more inputs on one path.
- **Looks.** Text weight, contrast and smoothness are judged by looking, beside Ghostty.

Keep it proportional: extend an existing test before adding one, one regression test per bug fix,
and delete tests in a file you touch when these rules rule them out.

## How

- Test the lowest layer that shows the behavior.
- Prefer recorded real-world fixtures (`tests/fixtures/`) over hand-built values for external
  data, such as key event sequences captured per platform and layout.
- No sleeps, no wall-clock timing, no retries. Await the event that marks the milestone.
- No mocks of our own logic. A fake is allowed only at an external boundary (window, GPU
  surface, host service).
- Isolation: tests never read or write the developer's config, state, live data, or a live rozi
  session.
- Live platform tests are `#[ignore]`d and refuse a live session. Run them in one of their own:
  `env -u DBUS_SESSION_BUS_ADDRESS TUI_LIPAN_ISOLATED_DBUS_TEST=1 dbus-run-session -- cargo test
  -p tui-lipan-desktop-window --lib live_isolated_dbus -- --ignored` (no notification server on
  that bus; add `TUI_LIPAN_EXPECT_DAEMON=1` with one).
- Before trusting a new fixture-driven test, break the assertion once and see it fail.
- GPU tests need no window and no system font, and run on a software adapter.
