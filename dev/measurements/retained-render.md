# Retained rendering costs

This local probe compares `3974a0a` with the row, shaping and atlas changes on
`perf/retained-render`. Both release builds used the native tui-lipan renderer
at `de94165` through a local path override. The workspace lockfile uses the
published framework.

The probe alternated two versions of a 200×60 text grid, changing one row
or every row. It timed scene conversion and offscreen rendering separately.
Each entry is the median of warmed run medians in microseconds.

| Content and damage | Scene before | Scene after | Render before | Render after |
| --- | ---: | ---: | ---: | ---: |
| ASCII, one row | 12.8 | 3.4 | 39.6 | 24.9 |
| Mostly blank, one row | 9.3 | 3.0 | 18.7 | 18.5 |
| Boxes and blocks, one row | 11.8 | 5.5 | 37.9 | 25.0 |
| Mixed Unicode, one row | 12.3 | 8.6 | 36.4 | 23.4 |
| ASCII, all rows | 716 | 145 | 1,278 | 462 |
| Mostly blank, all rows | 522 | 128 | 69 | 39 |
| Boxes and blocks, all rows | 650 | 249 | 1,141 | 462 |
| Mixed Unicode, all rows | 670 | 428 | 1,086 | 393 |

The scene runs used one core of a Ryzen 7 9700X and four alternating runs of
130 updates. The render runs used two alternating runs of 60 updates on an
RX 9070 XT with Vulkan and Mesa 26.3.1 on Linux. Each run discarded 20 warmups.
The font was the embedded JetBrains Mono Regular at scale 1. Mixed text
included combining marks and wide characters with the test font's fallback.

All eight final RGBA hashes matched. Render time covers the CPU call through
submission. Readback ran after the timed loop. These figures exclude display
latency, the compositor, application layout and idle behavior.

The speedup trades some retained memory for less repeated work. The ASCII
table has 376 slots per font set. Rows and draw batches retain their vector
capacity. A measured glyph keeps its atlas position for the current batch.
A flush ends that guarantee, even within a single frame.
