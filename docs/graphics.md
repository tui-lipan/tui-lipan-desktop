# Graphics

The desktop frontend renders cell grids, per-surface origins, clips and opacity, all five underline
styles with independent underline colors, strikethrough, cursors, and row-level damage directly on
the GPU. OSC 8 hyperlink runs are retained as structured per-row data in `FrameScene`.

Retained images (`Surface::images`) and pixel effects are milestone 5 and are currently left undrawn
(their underlying cells remain visible).
