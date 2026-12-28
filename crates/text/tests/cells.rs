//! Placing graphemes on cells, with the fonts in `tests/fonts`.
#![allow(clippy::unwrap_used, reason = "test helpers")]

use std::collections::BTreeMap;
use std::path::Path;

use tui_lipan_desktop_text::{
    FaceStyle, FontConfig, Fonts, GlyphFormat, GlyphImage, Ligatures, LogicalPx, PixelOffset,
    PixelSize, PlacedGlyph, ScaleFactor, ShapeCell,
};

fn font(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fonts")
        .join(name);
    std::fs::read(path).unwrap()
}

fn fonts(config: FontConfig, scale: f64) -> Fonts {
    let files = [
        "JetBrainsMono-Regular.ttf",
        "JetBrainsMono-Bold.ttf",
        "JetBrainsMono-Italic.ttf",
        "NotoSansCJK.otf",
        "NotoColorEmoji.ttf",
        "Icons.ttf",
    ];
    Fonts::with_font_data(config, ScaleFactor(scale), files.map(font)).unwrap()
}

fn config() -> FontConfig {
    FontConfig {
        families: vec!["JetBrains Mono".into()],
        size: LogicalPx(16.0),
        ..FontConfig::default()
    }
}

fn cell(column: u16, width: u8, grapheme: &str) -> ShapeCell<'_> {
    ShapeCell {
        column,
        width,
        grapheme,
        style: FaceStyle::Regular,
    }
}

fn shape(fonts: &mut Fonts, cells: &[ShapeCell<'_>]) -> Vec<PlacedGlyph> {
    let mut out = Vec::new();
    fonts.shape(cells, &mut out);
    out
}

/// The only glyph of a cell, and its image.
fn draw(fonts: &mut Fonts, width: u8, grapheme: &str) -> GlyphImage {
    let glyphs = shape(fonts, &[cell(0, width, grapheme)]);
    assert_eq!(glyphs.len(), 1, "{grapheme:?}: {glyphs:?}");
    fonts.rasterize(glyphs[0].key).unwrap()
}

#[test]
fn metrics_match_ghostty_at_every_scale() {
    // The cells Ghostty 1.4 gives JetBrains Mono at 9pt and 12pt, and the baselines they imply.
    let expected = [
        (12.0, 1.0, (7, 16, 12)),
        (12.0, 1.25, (9, 20, 16)),
        (12.0, 1.5, (11, 24, 19)),
        (12.0, 2.0, (14, 32, 25)),
        (16.0, 1.0, (10, 21, 16)),
        (16.0, 1.25, (12, 26, 20)),
        (16.0, 1.5, (14, 32, 25)),
        (16.0, 2.0, (19, 42, 32)),
    ];
    for (size, scale, (width, height, baseline)) in expected {
        let config = FontConfig {
            size: LogicalPx(size),
            ..config()
        };
        let metrics = fonts(config, scale).metrics();
        assert_eq!(
            metrics.cell,
            PixelSize { width, height },
            "{size} at {scale}"
        );
        assert_eq!(metrics.baseline, baseline, "{size} at {scale}");
        assert!(metrics.underline_position + metrics.underline_thickness <= height);
    }
}

#[test]
fn glyphs_from_other_fonts_stay_in_their_cells() {
    for scale in [1.0, 1.25, 1.5, 2.0] {
        let mut fonts = fonts(config(), scale);
        let cell = fonts.metrics().cell;
        let cases = [
            ("漢", 2, GlyphFormat::Mask),
            ("한", 2, GlyphFormat::Mask),
            ("\u{F07B}", 1, GlyphFormat::Mask),
            ("\u{F418}", 1, GlyphFormat::Mask),
            ("😀", 2, GlyphFormat::Color),
            ("❤\u{FE0F}", 2, GlyphFormat::Color),
            ("👋🏽", 2, GlyphFormat::Color),
            ("👨\u{200D}👩\u{200D}👧", 2, GlyphFormat::Color),
            ("🇵🇱", 2, GlyphFormat::Color),
        ];
        for (grapheme, width, format) in cases {
            let image = draw(&mut fonts, width, grapheme);
            assert_eq!(image.format, format, "{grapheme:?}");
            let right = image.offset.x + image.size.width.cast_signed();
            let bottom = image.offset.y + image.size.height.cast_signed();
            let room = (u32::from(width) * cell.width).cast_signed();
            // Coverage may reach one pixel over an edge.
            assert!(
                image.offset.x >= -1
                    && image.offset.y >= -1
                    && right <= room + 1
                    && bottom <= cell.height.cast_signed() + 1,
                "{grapheme:?} at {scale}: {:?} {:?} in {room}x{}",
                image.offset,
                image.size,
                cell.height,
            );
            // Emoji are centered; wide text starts at its first cell.
            if format == GlyphFormat::Color {
                let right_gap = room - right;
                assert!(
                    (image.offset.x - right_gap).abs() <= 3,
                    "{grapheme:?} is off center"
                );
            }
        }
    }
}

/// The coverage of each row of a glyph, by its distance from the top of the cell.
fn rows(image: &GlyphImage) -> BTreeMap<i32, u32> {
    let width = image.size.width as usize;
    (image.offset.y..)
        .zip(image.pixels.chunks(width))
        .map(|(y, row)| (y, row.iter().map(|&pixel| u32::from(pixel)).sum()))
        .collect()
}

#[test]
fn small_marks_keep_apart_and_do_not_distort_their_letter() {
    let nine_points = FontConfig {
        size: LogicalPx(12.0),
        ..config()
    };
    let mut fonts = fonts(nine_points, 1.0);
    let mut out = Vec::new();
    fonts.shape(
        &[ShapeCell {
            style: FaceStyle::Bold,
            ..cell(0, 1, "i")
        }],
        &mut out,
    );
    // The row between dot and stem is empty.
    let dotted = rows(&fonts.rasterize(out[0].key).unwrap());
    assert_eq!(dotted[&4], 0, "{dotted:?}");

    // A cedilla leaves the top of the letter where it is.
    let bare = rows(&draw(&mut fonts, 1, "c"));
    let marked = rows(&draw(&mut fonts, 1, "ç"));
    assert_eq!(bare.keys().next(), marked.keys().next());
    let difference = bare[&5].abs_diff(marked[&5]);
    assert!(difference < 60, "{bare:?} {marked:?}");
}

#[test]
fn ideographs_are_sized_by_hinted_text() {
    // The pixels Ghostty 1.4 covers: the em grows from 15 to 17, and from 24 to 26.5.
    for (scale, width) in [(1.25, 17), (2.0, 26)] {
        let nine_points = FontConfig {
            size: LogicalPx(12.0),
            ..config()
        };
        let mut fonts = fonts(nine_points, 1.0);
        fonts.set_scale(ScaleFactor(scale)).unwrap();
        let image = draw(&mut fonts, 2, "水");
        assert_eq!(image.size.width, width, "at {scale}");
    }
}

#[test]
fn icons_use_a_blank_cell_after_them_but_nothing_else() {
    let mut fonts = fonts(config(), 2.0);
    let mut width = |after| {
        let glyphs = shape(&mut fonts, &[cell(0, 1, "\u{F07B}"), cell(1, 1, after)]);
        fonts.rasterize(glyphs[0].key).unwrap().size.width
    };
    let cell_width = 19;
    assert!(width(" ") > cell_width + 1);
    assert!(width("x") <= cell_width + 1);
    assert!(width("\u{F418}") <= cell_width + 1);
}

#[test]
fn marks_stay_in_the_cell_of_their_base() {
    let mut fonts = fonts(config(), 1.0);
    let glyphs = shape(&mut fonts, &[cell(3, 1, "x\u{0301}"), cell(4, 1, "y")]);
    let columns: Vec<_> = glyphs.iter().map(|glyph| glyph.column).collect();
    assert_eq!(columns, [3, 3, 4]);
}

#[test]
fn ligatures_form_only_when_enabled_and_only_across_adjacent_cells() {
    let arrow = [cell(0, 1, "-"), cell(1, 1, ">")];
    let apart = [cell(0, 1, "-"), cell(5, 1, ">")];
    let keys = |glyphs: Vec<PlacedGlyph>| glyphs.into_iter().map(|g| g.key).collect::<Vec<_>>();

    let mut off = fonts(config(), 1.0);
    let alone = keys(shape(&mut off, &apart));
    assert_eq!(keys(shape(&mut off, &arrow)), alone);

    let mut on = fonts(
        FontConfig {
            ligatures: Ligatures::On,
            ..config()
        },
        1.0,
    );
    let mut alone = keys(shape(&mut on, &apart[..1]));
    alone.extend(keys(shape(&mut on, &apart[1..])));
    assert_eq!(keys(shape(&mut on, &apart)), alone);
    assert_ne!(keys(shape(&mut on, &arrow)), alone);
}

#[test]
fn a_missing_face_is_synthesized_and_a_present_one_is_not() {
    let width_of = |fonts: &mut Fonts, style| {
        let mut out = Vec::new();
        let grapheme = "漢";
        fonts.shape(
            &[ShapeCell {
                column: 0,
                width: 2,
                grapheme,
                style,
            }],
            &mut out,
        );
        let image = fonts.rasterize(out[0].key).unwrap();
        image.pixels.iter().map(|&p| u64::from(p)).sum::<u64>()
    };
    let mut fonts = fonts(config(), 2.0);
    let regular = width_of(&mut fonts, FaceStyle::Regular);
    assert!(width_of(&mut fonts, FaceStyle::Bold) > regular * 11 / 10);

    // JetBrains Mono's own bold italic is absent here, its bold and italic are not.
    let mut out = Vec::new();
    for style in [FaceStyle::Bold, FaceStyle::Italic, FaceStyle::BoldItalic] {
        fonts.shape(
            &[ShapeCell {
                column: 0,
                width: 1,
                grapheme: "a",
                style,
            }],
            &mut out,
        );
    }
    let images: Vec<_> = out
        .iter()
        .map(|glyph| fonts.rasterize(glyph.key).unwrap())
        .collect();
    assert_ne!(images[0], images[1]);
    assert_ne!(images[1], images[2]);
}

#[test]
fn blocks_fill_their_cell_at_every_scale() {
    for scale in [1.0, 1.25, 1.5, 2.0] {
        let mut fonts = fonts(config(), scale);
        let cell = fonts.metrics().cell;
        let block = draw(&mut fonts, 1, "█");
        assert_eq!((block.size, block.offset), (cell, PixelOffset::default()));
        assert!(block.pixels.iter().all(|&pixel| pixel == 255));
    }
}

#[test]
fn keys_from_another_scale_or_other_fonts_are_stale() {
    let mut other = fonts(config(), 1.0);
    let mut fonts = fonts(config(), 1.0);
    let before = shape(&mut fonts, &[cell(0, 1, "a")])[0].key;
    assert_eq!(other.rasterize(before), None);
    fonts.set_scale(ScaleFactor(2.0)).unwrap();
    assert_eq!(fonts.rasterize(before), None);
    let after = shape(&mut fonts, &[cell(0, 1, "a")])[0].key;
    assert!(fonts.rasterize(after).is_some());
}

#[test]
fn a_character_no_font_has_shows_the_replacement() {
    let mut fonts = fonts(config(), 1.0);
    let unknown = shape(&mut fonts, &[cell(0, 1, "\u{10348}")]);
    let replacement = shape(&mut fonts, &[cell(0, 1, "\u{FFFD}")]);
    assert_eq!(unknown, replacement);
    assert_eq!(shape(&mut fonts, &[cell(0, 1, " "), cell(1, 1, "")]), []);
}

#[test]
fn spacing_scales_and_resizing_replaces_glyph_keys() {
    let scale = ScaleFactor(2.0);
    let mut fonts = fonts(config(), scale.0);
    let original = fonts.metrics();
    let spaced = fonts
        .reconfigured(
            FontConfig {
                adjust_cell_height: LogicalPx(3.0),
                ..config()
            },
            scale,
        )
        .unwrap()
        .metrics();
    assert_eq!(spaced.cell.width, original.cell.width);
    assert_eq!(spaced.cell.height, original.cell.height + 6);
    assert_eq!(spaced.baseline, original.baseline + 3);

    let glyph = shape(&mut fonts, &[cell(0, 1, "A")])[0].key;
    fonts.set_size(LogicalPx(20.0), scale).unwrap();
    assert!(fonts.metrics().cell.width > original.cell.width);
    assert!(fonts.rasterize(glyph).is_none());
}

#[test]
fn pixel_line_preserves_clusters_and_sizes_each_run_before_fitting() {
    use tui_lipan_desktop_text::LineSpan;
    let mut fonts = fonts(config(), 1.0);
    let spans = [
        LineSpan {
            text: "M",
            style: FaceStyle::Regular,
            monospace: true,
        },
        LineSpan {
            text: "éM",
            style: FaceStyle::Bold,
            monospace: true,
        },
    ];
    let line = fonts.shape_line(&spans, 24.0, 128.0, 32.0);
    assert_eq!(line.glyphs.len(), 3);
    assert_eq!(line.glyphs[1].cluster, 1..3);
    assert_eq!(line.glyphs[2].span, 1);
    assert_ne!(line.glyphs[0].key, line.glyphs[2].key);
    let natural = fonts.rasterize(line.glyphs[0].key).unwrap();
    let small = fonts.shape_line(&spans, 12.0, 128.0, 32.0);
    assert!(fonts.rasterize(small.glyphs[0].key).unwrap().size.height < natural.size.height);
    let fitted = fonts.shape_line(&spans, 24.0, 24.0, 32.0);
    let narrow = fonts.rasterize(fitted.glyphs[0].key).unwrap();
    assert!(narrow.size.width < natural.size.width);
    assert_eq!(natural.size.height, narrow.size.height);
    assert!((fitted.width - 24.0).abs() < 0.01);
}
