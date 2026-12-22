# Evaluation

What decides whether the project goes on, and how to measure it. The reference is the same
application in Ghostty with the same font, size, grid, scale, refresh rate and workload.

## Gate A: is the text good enough

After milestone 1. Judged by eye on captures at scale 1, 1.25, 1.5 and 2, light and dark.

| Check | Pass |
| --- | --- |
| Body text weight and sharpness | Comparable to Ghostty |
| Box drawing, blocks, braille, powerline | No seams at any scale |
| Nerd Font icons, emoji, CJK, combining marks | Correct cells, no clipping |
| Live resize | No stale or stretched frames left behind |
| Typing in a real application | Feels right |

Stop if text is worse and there is no concrete fix. Do not judge speed here: the milestone 1 frame
source (`CapturedFrame`, one `String` per cell, full repaint, polled) is slower than the real path.

## Gate B: is the real path good enough

After milestone 4, release builds.

| Metric | Pass |
| --- | --- |
| Input to present, median and p99 | Comparable to Ghostty or better |
| Frame pacing under motion and output | No visible unevenness |
| Idle | No frames, no periodic wakeups |
| Output flood, 1, 4 and 16 panes | Input stays responsive; no worse than the reference |
| Rapid resize | Settles on the final size, no artifacts |
| Memory, 1 and 16 panes | No more than Ghostty and the application together |
| Cold start to first frame | Comparable |

Being on par is enough: the case for going on is control (shortcuts, images, consistency,
accessibility, motion), not speed.

Besides the numbers: name two or more things native rozi does for real users that rozi in Ghostty
cannot, and have people who use rozi confirm they would switch for them. Without that, stop.

## Method

- Run `scripts/gate-b --runs 5 --out dev/measurements/<run-set>.md` (builds release
  `crates/desktop/examples/gate_b_bench.rs` and runs the same `tui-lipan` component tree in both
  `--desktop` and `--terminal` inside Ghostty).
- Isolated headless `sway` (`2000x1500@60Hz`, scale `1.25`, `default_border none`), private
  Ghostty config (`--config-default-files=false`, isolated `XDG_*`, no D-Bus/portals), identical
  font (`JetBrainsMono Nerd Font`, `12` logical px / `9` pt), default environment (never overrides
  `VK_DRIVER_FILES`).
- Record revision, dirty state, upstream `tui-lipan` revision, GPU and driver, compositor,
  display scale and refresh rate, font, and power profile.
- Idle machine (coordinate a quiet window if shared), at least five runs; report median and spread.
- Measurement definitions:
  - **Input to queue-present**: `>= 500` keys via one persistent `wtype` stream. Measured for both
    desktop and Ghostty from `WAYLAND_DEBUG=1` timestamps (`wl_keyboard.key(..., 1)` to next
    non-empty main-surface `wl_surface.commit()`), and cross-checked on desktop via
    `DesktopOptions::with_metrics` (`queued_us`).
  - **Input to visible**: `scripts/gate-b --metrics trace --runs 3 --keys 200`, desktop only. Follows
    each key from injection through every step of `with_metrics` to the compositor's
    `wp_presentation` feedback, and lists what stays unmeasured. Headless sway has no scanout: its
    feedback carries no hardware evidence, and `visible` there is only the hand-off to a virtual
    output. For a scanout time, run an app with `gallery -- --metrics <path>` on a real output.
  - **Frame pacing**: inter-commit intervals on the main `wl_surface` under 60 Hz animation and
    during output flood; report the full distribution (`min`, `p10`/`p50`/`p90`/`p95`/`p99`, `max`).
  - **Idle**: 30 s settled window after 2.5 s settle; count main-surface commits, all-thread
    context switches (`/proc/<pid>/task/*/status`), and CPU (`utime + stime`) across the entire
    process tree (desktop vs. Ghostty + app).
  - **Output flood (1, 4, 16 panes)**: bounded colored ANSI output across `ManagedTerminal` panes
    synchronized via a trigger file; end-to-end throughput from flood start to UI-thread completion
    of all panes, host + app CPU (excluding flood generators), app keys handled before completion,
    Wayland key-to-commit latency, and commit pacing during the flood.
  - **Rapid resize storm**: 25 rapid floating `swaymsg resize set` steps at 25 ms spacing ending
    at `1000x700` logical (`1250x875` px at 1.25 scale); check final geometry and pixel-for-pixel
    equality against a fresh window opened directly at the same size.
  - **Memory (PSS)**: sum of `Pss:` from `/proc/<pid>/smaps_rollup` across the entire process tree
    with 1 and 16 idle panes after settling.
  - **Cold start to first commit**: `Popen` spawn to first non-empty main-surface
    `wl_surface.commit()` after `ack_configure` via `WAYLAND_DEBUG=1` (same method for both;
    desktop cross-checked with `cold_start_us`), in the default environment.
- Submitting GPU work is not presentation. State which one a number measures.
- Keep results in `dev/measurements/`, one file per run set, with the raw data's summary.

## Open

- Input to light. Presentation feedback ends at scanout at best; the panel's response and the time
  before the compositor gets the key need a camera or a light sensor. Name the boundary a number ends at.
