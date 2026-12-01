# Gate B Cold-Start Remeasurement (2026-12-01, stale NVIDIA ICD removed)

> **Environment change**: `nvidia-utils` and `lib32-nvidia-utils` were removed from this AMD-only
> host, leaving only `/usr/share/vulkan/icd.d/radeon_icd.json` in the default environment (no
> Vulkan loader variables set). The earlier Gate B run set in `dev/measurements/gate-b-2026-12-01.md`
> was kept unchanged; its cold-start numbers (`1215.2 ms` desktop) were measured with the stale
> NVIDIA ICD (`nvidia_icd.json`) present.

## Environment

| Field | Value |
| --- | --- |
| Date | 2026-12-01 19:30:19 UTC |
| `tui-lipan-desktop` rev | `4a9c547 (clean)` |
| `tui-lipan` rev | `a39bdae (clean)` |
| Build | release (`cargo build --release -p tui-lipan-desktop --example gate_b_bench`) |
| Kernel | Linux 7.3.6-5-omarchy x86_64 |
| CPU | AMD Ryzen 7 9700X 8-Core Processor |
| GPU / Driver | deviceName         = AMD Radeon RX 9070 XT (RADV GFX1201); driverInfo         = Mesa 26.3.1-arch1.3; deviceName         = AMD Ryzen 7 9700X 8-Core Processor (RADV RAPHAEL_MENDOCINO); driverInfo         = Mesa 26.3.1-arch1.3 |
| Power profile | `performance` |
| Compositor | `sway version 1.12` (headless, `default_border none`) |
| Display | 2000x1500 @ 60.00 Hz, scale 1.25 |
| Reference | `Ghostty 1.4.0+omarchy.2` (private config, isolated XDG, no portal/bus) |
| Font | JetBrainsMono Nerd Font (desktop 12.0 logical px / Ghostty 9 pt) |
| `rustc` | `rustc 1.96.1 (31fca3adb 2026-06-26)` |
| `VK_DRIVER_FILES` | `<unset (default environment)>` |
| Vulkan ICDs present | `/usr/share/vulkan/icd.d/radeon_icd.json` only |
| Runs per condition | 5 |
| Machine quietness | Shared host (loadavg `2.34` at end; no active cargo builds in this session) |

## Method

Both desktop and Ghostty run the exact same `gate_b_bench --mode idle --first-view-file <path>`
workload in isolated headless `sway` (`2000x1500@60Hz`, scale `1.25`), measured from `Popen`
spawn via `WAYLAND_DEBUG=1` timestamps:

- **First commit**: first non-empty `wl_surface.attach(wl_buffer)` + `wl_surface.commit()` on the
  main `xdg_surface` after `ack_configure`.
- **`BenchApp::view()`**: timestamp written on the component's first `view()` call (same code path
  for both `--desktop` and `--terminal`).
- **First painted commit**: first non-empty main-surface `wl_surface.commit()` at or after
  `BenchApp::view()`. On desktop, commit `#1` always follows `view()` and already holds the painted
  frame. On Ghostty, commits `#1` and `#2` occur before the child TUI reaches `view()` (empty
  window map/configure); commit `#3` is the first commit that can contain the child's first painted
  frame.

## Results: Headless sway, `DISPLAY` unset

| Target & Method | First commit (spread) | `BenchApp::view()` (spread) | First painted commit (spread) | Notes / Cross-check |
| --- | --- | --- | --- | --- |
| Desktop (`WAYLAND_DEBUG`) | 24.2 ms (23.3–26.7) | 9.0 ms (8.5–9.7) | 24.2 ms (23.3–26.7) | Commit #1; `MetricsLog` `cold_start_us`: 23.1 ms (22.4–25.8) |
| Ghostty (`WAYLAND_DEBUG`) | 97.3 ms (94.2–98.9) | 126.1 ms (123.2–139.6) | 147.6 ms (133.6–161.7) | Commit #3 (commits #1 and #2 precede child `BenchApp::view()`) |

## Results: Headless sway, `DISPLAY=:0` inherited

| Target & Method | First commit (spread) | `BenchApp::view()` (spread) | First painted commit (spread) | Notes / Cross-check |
| --- | --- | --- | --- | --- |
| Desktop (`WAYLAND_DEBUG`) | 23.9 ms (21.6–24.1) | 8.5 ms (7.9–8.6) | 23.9 ms (21.6–24.1) | Commit #1; `MetricsLog` `cold_start_us`: 22.9 ms (20.9–23.2) |
| Ghostty (`WAYLAND_DEBUG`) | 99.1 ms (97.9–104.6) | 127.2 ms (124.3–131.6) | 136.7 ms (135.1–151.0) | Commit #3 (commits #1 and #2 precede child `BenchApp::view()`) |

## Caveat on Ghostty first painted commit

The `--first-view-file` timestamp marks when `gate_b_bench --terminal` enters `BenchApp::view()`,
shortly before `App::run()` flushes the rendered ANSI frame to Ghostty's PTY. Any Ghostty commit
prior to `BenchApp::view()` (`#1` and `#2` in all 10 runs) strictly precedes the child's first
paint. Commit `#3` is the first Wayland commit after `BenchApp::view()` (11–36 ms later); it is
a lower bound on when the painted child pixels land if Ghostty had an unrelated commit queued in
between, though the next commit in idle mode does not occur until Ghostty's 600 ms timer.

## Raw per-run summary (JSON)

```json
{
  "without_display": {
    "desktop": {
      "runs": [
        {
          "run": 1,
          "first_commit_ms": 26.71647071838379,
          "first_view_ms": 9.157419204711914,
          "first_painted_commit_ms": 26.71647071838379,
          "painted_commit_index": 1,
          "total_startup_commits": 3,
          "metrics_cold_ms": 25.813
        },
        {
          "run": 2,
          "first_commit_ms": 23.285388946533203,
          "first_view_ms": 8.476495742797852,
          "first_painted_commit_ms": 23.285388946533203,
          "painted_commit_index": 1,
          "total_startup_commits": 3,
          "metrics_cold_ms": 22.462
        },
        {
          "run": 3,
          "first_commit_ms": 23.302793502807617,
          "first_view_ms": 8.581876754760742,
          "first_painted_commit_ms": 23.302793502807617,
          "painted_commit_index": 1,
          "total_startup_commits": 3,
          "metrics_cold_ms": 22.355
        },
        {
          "run": 4,
          "first_commit_ms": 24.18208122253418,
          "first_view_ms": 9.002923965454102,
          "first_painted_commit_ms": 24.18208122253418,
          "painted_commit_index": 1,
          "total_startup_commits": 3,
          "metrics_cold_ms": 23.101
        },
        {
          "run": 5,
          "first_commit_ms": 24.656057357788086,
          "first_view_ms": 9.740829467773438,
          "first_painted_commit_ms": 24.656057357788086,
          "painted_commit_index": 1,
          "total_startup_commits": 3,
          "metrics_cold_ms": 23.827
        }
      ]
    },
    "ghostty": {
      "runs": [
        {
          "run": 1,
          "first_commit_ms": 98.9079475402832,
          "first_view_ms": 126.08909606933594,
          "first_painted_commit_ms": 161.7300510406494,
          "painted_commit_index": 3,
          "total_startup_commits": 3,
          "metrics_cold_ms": null
        },
        {
          "run": 2,
          "first_commit_ms": 94.1917896270752,
          "first_view_ms": 135.73980331420898,
          "first_painted_commit_ms": 147.5808620452881,
          "painted_commit_index": 3,
          "total_startup_commits": 4,
          "metrics_cold_ms": null
        },
        {
          "run": 3,
          "first_commit_ms": 97.33009338378906,
          "first_view_ms": 139.59097862243652,
          "first_painted_commit_ms": 150.67601203918457,
          "painted_commit_index": 3,
          "total_startup_commits": 4,
          "metrics_cold_ms": null
        },
        {
          "run": 4,
          "first_commit_ms": 96.44961357116699,
          "first_view_ms": 123.19564819335938,
          "first_painted_commit_ms": 133.63265991210938,
          "painted_commit_index": 3,
          "total_startup_commits": 4,
          "metrics_cold_ms": null
        },
        {
          "run": 5,
          "first_commit_ms": 98.81091117858887,
          "first_view_ms": 126.10077857971191,
          "first_painted_commit_ms": 136.34276390075684,
          "painted_commit_index": 3,
          "total_startup_commits": 5,
          "metrics_cold_ms": null
        }
      ]
    }
  },
  "with_display": {
    "desktop": {
      "runs": [
        {
          "run": 1,
          "first_commit_ms": 21.584033966064453,
          "first_view_ms": 7.884025573730469,
          "first_painted_commit_ms": 21.584033966064453,
          "painted_commit_index": 1,
          "total_startup_commits": 3,
          "metrics_cold_ms": 20.941
        },
        {
          "run": 2,
          "first_commit_ms": 23.916244506835938,
          "first_view_ms": 8.494138717651367,
          "first_painted_commit_ms": 23.916244506835938,
          "painted_commit_index": 1,
          "total_startup_commits": 3,
          "metrics_cold_ms": 22.866
        },
        {
          "run": 3,
          "first_commit_ms": 23.702144622802734,
          "first_view_ms": 8.21828842163086,
          "first_painted_commit_ms": 23.702144622802734,
          "painted_commit_index": 1,
          "total_startup_commits": 3,
          "metrics_cold_ms": 22.748
        },
        {
          "run": 4,
          "first_commit_ms": 23.92578125,
          "first_view_ms": 8.510828018188477,
          "first_painted_commit_ms": 23.92578125,
          "painted_commit_index": 1,
          "total_startup_commits": 3,
          "metrics_cold_ms": 22.934
        },
        {
          "run": 5,
          "first_commit_ms": 24.141311645507812,
          "first_view_ms": 8.575439453125,
          "first_painted_commit_ms": 24.141311645507812,
          "painted_commit_index": 1,
          "total_startup_commits": 3,
          "metrics_cold_ms": 23.232
        }
      ]
    },
    "ghostty": {
      "runs": [
        {
          "run": 1,
          "first_commit_ms": 104.60972785949707,
          "first_view_ms": 131.55269622802734,
          "first_painted_commit_ms": 150.95877647399902,
          "painted_commit_index": 3,
          "total_startup_commits": 4,
          "metrics_cold_ms": null
        },
        {
          "run": 2,
          "first_commit_ms": 98.91796112060547,
          "first_view_ms": 127.19988822937012,
          "first_painted_commit_ms": 136.65103912353516,
          "painted_commit_index": 3,
          "total_startup_commits": 5,
          "metrics_cold_ms": null
        },
        {
          "run": 3,
          "first_commit_ms": 99.05219078063965,
          "first_view_ms": 125.84209442138672,
          "first_painted_commit_ms": 136.40213012695312,
          "painted_commit_index": 3,
          "total_startup_commits": 4,
          "metrics_cold_ms": null
        },
        {
          "run": 4,
          "first_commit_ms": 97.9013442993164,
          "first_view_ms": 124.3281364440918,
          "first_painted_commit_ms": 135.12229919433594,
          "painted_commit_index": 3,
          "total_startup_commits": 4,
          "metrics_cold_ms": null
        },
        {
          "run": 5,
          "first_commit_ms": 99.38406944274902,
          "first_view_ms": 127.2420883178711,
          "first_painted_commit_ms": 137.35294342041016,
          "painted_commit_index": 3,
          "total_startup_commits": 5,
          "metrics_cold_ms": null
        }
      ]
    }
  }
}
```
