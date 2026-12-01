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
