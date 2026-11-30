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

- Record revision, dirty state, GPU and driver, compositor, display scale and refresh rate, font.
- Idle machine, fixed power profile, at least five runs; report median and spread.
- Count wakeups and CPU for the process, and for the reference count Ghostty plus the application.
- Submitting GPU work is not presentation. State which one a number measures.
- Keep results in `dev/measurements/`, one file per run set, with the raw data's summary.

## Open

- How to measure input to visible light. Candidates: compositor presentation feedback, or a camera.
  Until one is chosen, report input to queue-present and call it that.
