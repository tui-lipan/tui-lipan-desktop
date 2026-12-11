# Fonts

Choose the font and size the cell grid is drawn with. Cell size follows the first font and the
display scale, in whole pixels. Box drawing, blocks, braille, Powerline separators, git graph lines
and legacy computing symbols are drawn to fit the cell exactly, whatever the font.

| `FontConfig` | Meaning | Default |
| --- | --- | --- |
| `families` | Font families in order of preference | The system's monospace font |
| `size` | Em size in logical pixels; a point is 4/3 of one | 16 |
| `ligatures` | Combine characters across cells, such as `->` | Off |
| `features` | OpenType features of the configured fonts, such as `zero` | None |
| `variations` | Axes of the configured fonts, when they are variable | None |
| `hinting` | `Light` sharpens horizontal strokes, `None` keeps the font's shapes | `Light` |
| `icons` | `NextBlank` lets an icon use a blank cell after it, `OwnCells` does not | `NextBlank` |

`Fonts::missing_families` names configured families that are not installed.

## Characters the font lacks

Other configured families come first, then the fonts the system prefers, then any installed font that
has the character. On Linux the preference is fontconfig's, so its rules decide, for example, between
Chinese and Japanese shapes. Those glyphs are scaled to match the main font and kept inside their cells.
A character no font has is drawn as U+FFFD.

Emoji are drawn in color unless the text asks otherwise with a variation selector. Color fonts in
the COLRv1 or SVG formats are not supported; bitmap and COLRv0 fonts are.

Bold and italic use the family's own faces, and are synthesized only when there are none.

Set `FontConfig::adjust_cell_height` to add or remove vertical space in logical pixels
before display scaling. The renderer centers the natural line in the adjusted cell and
bounds the cell height to half through twice its natural height.

`DesktopOptions::with_window_font` accepts the same point-based settings as the live
`tui_lipan::host::WindowFont` service. One point is 4/3 logical pixels. A font change
preserves the window's pixel dimensions and sends the app a resize when the grid or its
cell dimensions change. Window zoom moves in one-point steps and resets to the configured
size. Changing the base font also resets zoom in that window. A window an app opens starts at the
zoom of the window that opened it.

Apps with a font picker can share a catalog with the renderer using
`DesktopOptions::with_system_fonts`. Call `SystemFonts::refresh_monospace_families` when opening
the picker, then apply the selection with the window font service. New windows use the latest
catalog. Open windows keep their fonts until the application reapplies their font settings.
