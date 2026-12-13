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

## Ordered images and cached glyphs

A follow-up compared desktop `cc3bf47` with the ordered placement and glyph
cache changes. Both builds used tui-lipan `56888f0` and the Linux hardware
above. The tables give medians of process medians in microseconds. Each
pair used fresh release processes on CPU 6, with the order balanced across pairs.

The first probe submitted the same scene repeatedly, with 12×12 placements
of one image and no text. Each call returned `Unchanged`. Twelve pairs each
ran 30 warmups and 300 timed calls per count. These times measure checking
a scene, excluding upload and drawing.

| Placements | Before | After |
| ---: | ---: | ---: |
| 0 | 0.822 | 0.771 |
| 1 | 0.942 | 0.852 |
| 16 | 1.77 | 1.14 |
| 128 | 22.37 | 3.11 |
| 512 | 245.53 | 9.69 |

Comparing positions in order makes this scan linear and preserves the
effect of overlapping images swapping or repeating. The swap reproduced
stale pixels before the change and matched a fresh full draw afterward.

The second probe timed the render call for the same 200×60 text workloads
as above. Ten pairs per workload discarded 20 warmups and timed 80 or 81
updates to check both final states. All 80 paired readback hashes matched.

| Content | One row before | One row after | All rows before | All rows after |
| --- | ---: | ---: | ---: | ---: |
| ASCII | 24.86 | 23.55 | 467.2 | 389.1 |
| Mostly blank | 16.62 | 16.56 | 39.4 | 36.4 |
| Boxes and blocks | 25.22 | 23.77 | 468.0 | 388.6 |
| Mixed Unicode | 24.52 | 22.85 | 398.9 | 328.0 |

The renderer checks background coverage lazily on upper surfaces and keeps
glyph cache hits separate from rasterization and atlas insertion. The
initial atlas textures survive the first frame if the cell size fits.
