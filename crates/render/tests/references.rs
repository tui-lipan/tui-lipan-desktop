//! One scene per drawing rule, compared with committed images.
//!
//! Linux only: the images are lavapipe's, and it is the software adapter CI can rely on. Other
//! adapters may differ from it by rounding, never by more than `TOLERANCE`.
#![cfg(target_os = "linux")]
#![allow(clippy::expect_used, reason = "test code")]

mod support;

use std::{
    env, fs,
    path::{Path, PathBuf},
};

use support::{
    Line, Table, add, add_image, add_recolor, channels, cursor, draw, fonts, picture, place, rect,
    renderer, rgb, scene,
};
use tui_lipan_desktop_render::{
    Cursor, CursorShape, Damage, DecorationKind, ImagePlane, Pixels, RecolorArea, RecolorId,
    Renderer, Rgba,
};
use tui_lipan_desktop_text::{FaceStyle, Fonts, PixelOffset, PixelRect, PixelSize};

/// Largest difference of a channel that still counts as the same color.
const TOLERANCE: u8 = 2;

/// Compares with `tests/references/<name>.png`. `UPDATE_REFERENCES=1` rewrites it.
fn assert_reference(name: &str, renderer: &Renderer, actual: &Pixels) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/references")
        .join(format!("{name}.png"));
    if env::var_os("UPDATE_REFERENCES").is_some() {
        let adapter = renderer.adapter().expect("adapter");
        assert!(
            adapter.software,
            "references come from a software GPU, not {adapter:?}"
        );
        fs::write(&path, actual.to_png().expect("png")).expect("written");
        return;
    }
    let expected = read_png(&path);
    let worst = (expected.rgba.iter().zip(&actual.rgba))
        .map(|(a, b)| a.abs_diff(*b))
        .max();
    if expected.size == actual.size && worst <= Some(TOLERANCE) {
        return;
    }
    let seen = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.png"));
    fs::write(&seen, actual.to_png().expect("png")).expect("written");
    panic!(
        "{} differs by up to {worst:?} on {:?}; drew {}",
        path.display(),
        renderer.adapter(),
        seen.display()
    );
}

fn read_png(path: &Path) -> Pixels {
    let file = fs::File::open(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let mut reader = png::Decoder::new(std::io::BufReader::new(file))
        .read_info()
        .expect("png");
    let mut rgba = vec![0; reader.output_buffer_size().expect("size")];
    let info = reader.next_frame(&mut rgba).expect("frame");
    Pixels {
        size: PixelSize {
            width: info.width,
            height: info.height,
        },
        rgba,
    }
}

/// Coverage is corrected for what is below: the same weight light on dark and dark on light, also
/// over a translucent background. Color glyphs are drawn as they are.
#[test]
fn text() {
    let mut fonts = fonts(1.0);
    let mut scene = scene(&fonts, 20, 5, rgb(0x0018_1825));
    let (light, dark) = (rgb(0x00cd_d6f4), rgb(0x0011_111b));
    let red = rgb(0x00d2_0f39);
    let glass = Rgba([0xf9, 0xe2, 0xaf, 0x99]);
    let lines = vec![
        Line::default().regular(&mut fonts, 0, "Light on dark gjpq", light),
        Line::default()
            .background(0..20, rgb(0x00ef_f1f5))
            .regular(&mut fonts, 0, "Dark on light", dark)
            .text(&mut fonts, 14, 1, FaceStyle::Bold, "bold", dark),
        Line::default().background(0..20, rgb(0x0040_a02b)).regular(
            &mut fonts,
            0,
            "Red on green",
            red,
        ),
        Line::default()
            .background(0..20, glass)
            .regular(&mut fonts, 0, "Dark on glass", dark),
        Line::default().text(&mut fonts, 0, 2, FaceStyle::Regular, "\u{1f600}", red),
    ];
    add(&mut scene, 1, (0.0, 0.0), 20, lines);
    let mut renderer = renderer();
    let pixels = draw(&mut renderer, &mut fonts, &scene);
    assert_reference("text", &renderer, &pixels);
}

/// Every line style, continuous where two of them meet. Underlines go under text, the
/// strikethrough over it.
#[test]
fn decorations() {
    let kinds = [
        DecorationKind::Underline,
        DecorationKind::DoubleUnderline,
        DecorationKind::CurlyUnderline,
        DecorationKind::DottedUnderline,
        DecorationKind::DashedUnderline,
        DecorationKind::Strikethrough,
    ];
    let mut renderer = renderer();
    for (scale, name) in [(1.0, "decorations"), (2.0, "decorations-2x")] {
        let mut fonts = fonts(scale);
        let mut scene = scene(&fonts, 14, 6, rgb(0x0018_1825));
        let lines = kinds
            .map(|kind| {
                Line::default()
                    .background(7..14, rgb(0x00ef_f1f5))
                    .regular(&mut fonts, 0, "gjpqy gjpqy gj", rgb(0x008c_8fa1))
                    .decoration(kind, 0..5, rgb(0x00f3_8ba8))
                    .decoration(kind, 5..11, rgb(0x001e_66f5))
            })
            .into();
        add(&mut scene, 1, (0.0, 0.0), 14, lines);
        let pixels = draw(&mut renderer, &mut fonts, &scene);
        assert_reference(name, &renderer, &pixels);
    }
}

/// A block recolors exactly the ink inside it, from its own row and its neighbors. The other
/// shapes leave text alone.
#[test]
fn cursors() {
    let mut renderer = renderer();
    let mut fonts = fonts(1.0);
    let shapes = [
        (
            "cursor-block",
            1..3,
            CursorShape::Block {
                text: rgb(0x0018_1825),
            },
        ),
        ("cursor-hollow", 1..2, CursorShape::Hollow),
        ("cursor-bar", 1..2, CursorShape::Bar),
        ("cursor-underline", 1..2, CursorShape::Underline),
    ];
    for (name, columns, shape) in shapes {
        let mut scene = scene(&fonts, 4, 3, rgb(0x0018_1825));
        let lines = (0..3)
            .map(|row| {
                Line::default()
                    .background(2..4, rgb(0x0045_475a))
                    .regular(&mut fonts, 0, "\u{c5}g\u{c5}g", rgb(0x00cd_d6f4))
                    .raised(row * 4)
                    .decoration(DecorationKind::CurlyUnderline, 0..4, rgb(0x00f3_8ba8))
                    .decoration(DecorationKind::Strikethrough, 0..4, rgb(0x00a6_e3a1))
            })
            .collect();
        add(&mut scene, 1, (0.0, 0.0), 4, lines);
        scene.cursor = Some(cursor(1, columns, shape, rgb(0x00f5_e0dc)));
        let pixels = draw(&mut renderer, &mut fonts, &scene);
        assert_reference(name, &renderer, &pixels);
    }
}

/// Surfaces stack, clip and snap to whole pixels. Opacity applies to the finished surface, with
/// its cursor, and cells without a background show what is below.
#[test]
fn surfaces() {
    let mut fonts = fonts(1.0);
    let mut scene = scene(&fonts, 16, 6, rgb(0x0018_1825));
    let text = rgb(0x00cd_d6f4);
    let under = (0..6)
        .map(|row| {
            Line::default()
                .background(
                    0..8,
                    if row % 2 == 0 {
                        rgb(0x0089_b4fa)
                    } else {
                        rgb(0x00f9_e2af)
                    },
                )
                .regular(&mut fonts, 0, "under under under", rgb(0x0058_5b70))
        })
        .collect();
    add(&mut scene, 1, (0.0, 0.0), 16, under);
    let faded = (0..2)
        .map(|_| {
            Line::default()
                .background(0..8, rgb(0x0031_3244))
                .regular(&mut fonts, 0, "faded Wg", text)
                .decoration(DecorationKind::Underline, 0..8, rgb(0x00f3_8ba8))
        })
        .collect();
    add(&mut scene, 2, (30.4, 10.6), 8, faded);
    scene.surfaces[1].opacity = 0.6;
    let clear = (0..2)
        .map(|_| Line::default().regular(&mut fonts, 0, "see through", rgb(0x0011_111b)))
        .collect();
    add(&mut scene, 3, (9.5, 70.0), 11, clear);
    scene.surfaces[2].clip = PixelRect {
        origin: PixelOffset { x: 14, y: 75 },
        size: PixelSize {
            width: 80,
            height: 30,
        },
    };
    scene.cursor = Some(Cursor {
        surface: scene.surfaces[1].id,
        ..cursor(0, 1..2, CursorShape::Block { text: rgb(0) }, text)
    });

    let mut renderer = renderer();
    let pixels = draw(&mut renderer, &mut fonts, &scene);
    assert_reference("surfaces", &renderer, &pixels);
}

/// Images over cell backgrounds, below and above text, blended in linear light with their own
/// alpha, shown only where visible, and faded with their surface.
#[test]
fn images() {
    let mut fonts = fonts(1.0);
    let mut scene = scene(&fonts, 20, 6, rgb(0x0018_1825));
    let text = rgb(0x00cd_d6f4);
    let lines = (0..6)
        .map(|row| {
            Line::default()
                .background(
                    0..10,
                    if row % 2 == 0 {
                        rgb(0x0031_3244)
                    } else {
                        rgb(0x00a6_e3a1)
                    },
                )
                .regular(&mut fonts, 0, "under and over text", text)
        })
        .collect();
    add(&mut scene, 1, (0.0, 0.0), 20, lines);
    // Red to blue, transparent at the left to opaque at the right.
    add_image(
        &mut scene,
        1,
        0,
        picture(60, 60, |x, y| {
            let along = |value: u32| u8::try_from(value * 255 / 59).unwrap_or(u8::MAX);
            [along(59 - y), 40, along(y), along(x)]
        }),
    );
    place(
        &mut scene,
        1,
        rect(0, 0, 60, 60),
        rect(4, 4, 60, 60),
        ImagePlane::BelowText,
    );
    // Half transparent white over text, showing only in two places.
    add_image(
        &mut scene,
        2,
        0,
        picture(70, 40, |_, _| [255, 255, 255, 128]),
    );
    place(
        &mut scene,
        2,
        rect(0, 0, 70, 40),
        rect(80, 10, 70, 40),
        ImagePlane::AboveText,
    );
    scene.surfaces[0].images[1].visible = vec![rect(80, 10, 30, 40), rect(120, 30, 30, 20)];
    // An opaque checkerboard in a surface at half opacity, over the first image.
    add_image(
        &mut scene,
        3,
        0,
        picture(20, 20, |x, y| {
            if (x / 5 + y / 5) % 2 == 0 {
                [250, 179, 135, 255]
            } else {
                [17, 17, 27, 255]
            }
        }),
    );
    let over = (0..2)
        .map(|_| Line::default().regular(&mut fonts, 0, "fade", text))
        .collect();
    add(&mut scene, 2, (40.0, 40.0), 4, over);
    scene.surfaces[1].opacity = 0.5;
    place(
        &mut scene,
        3,
        rect(0, 0, 20, 20),
        rect(0, 0, 20, 20),
        ImagePlane::AboveText,
    );

    let mut renderer = renderer();
    let pixels = draw(&mut renderer, &mut fonts, &scene);
    assert_reference("images", &renderer, &pixels);
}

/// A recolor maps each texel's color through its table, exactly, in its area alone: a table of
/// channels, and a cube looked up at the levels the color falls in.
#[test]
fn images_recolored() {
    let mut fonts = fonts(1.0);
    let mut scene = scene(&fonts, 6, 2, rgb(0x0018_1825));
    add(
        &mut scene,
        1,
        (0.0, 0.0),
        6,
        vec![Line::default(), Line::default()],
    );
    let color = |x: u32, y: u32| {
        let value = |value: u32| u8::try_from(value).unwrap_or(u8::MAX);
        [value(x * 6), value(y * 12), value(255 - x * 3), 255]
    };
    add_image(&mut scene, 1, 0, picture(40, 20, color));
    place(
        &mut scene,
        1,
        rect(0, 0, 40, 20),
        rect(0, 0, 40, 20),
        ImagePlane::AboveText,
    );
    add_recolor(&mut scene, 1, channels(|_, value| 255 - value));
    let levels = 4;
    let cube = |index: usize| {
        let value = |value: usize| u8::try_from(value).unwrap_or(u8::MAX);
        [value(index * 4), value(255 - index * 2), value(index)]
    };
    let colors = (0..levels * levels * levels).map(cube).collect();
    add_recolor(&mut scene, 2, Table::Cube { levels, colors });
    scene.surfaces[0].images[0].recolored = vec![
        RecolorArea {
            area: rect(0, 0, 20, 20),
            recolor: RecolorId(1),
        },
        RecolorArea {
            area: rect(20, 0, 10, 20),
            recolor: RecolorId(2),
        },
    ];

    let mut renderer = renderer();
    let pixels = draw(&mut renderer, &mut fonts, &scene);
    let width = scene.size.width as usize;
    for y in 0..20 {
        for x in 0..40 {
            let at = (y as usize * width + x as usize) * 4;
            let [r, g, b, _] = color(x, y);
            let expected = match x {
                0..20 => [255 - r, 255 - g, 255 - b],
                20..30 => {
                    let level = |value: u8| usize::from(value) * levels / 256;
                    cube((level(r) * levels + level(g)) * levels + level(b))
                }
                _ => [r, g, b],
            };
            assert_eq!(pixels.rgba[at..at + 3], expected, "at {x}, {y}");
        }
    }
}

/// A split surface's `BackdropTransform` dims/tints images on surfaces below it and composes
/// with any existing `Channels` or `Cube` recolor table already applied to those images.
#[test]
fn images_recolored_under_split_backdrop_compose() {
    use tui_lipan_desktop_render::BackdropTransform;

    let mut fonts = fonts(1.0);
    let mut scene = scene(&fonts, 6, 2, rgb(0x0018_1825));
    add(
        &mut scene,
        1,
        (0.0, 0.0),
        6,
        vec![Line::default(), Line::default()],
    );
    let color = |x: u32, y: u32| {
        let value = |value: u32| u8::try_from(value).unwrap_or(u8::MAX);
        [value(x * 6), value(y * 12), value(255 - x * 3), 255]
    };
    add_image(&mut scene, 1, 0, picture(40, 20, color));
    place(
        &mut scene,
        1,
        rect(0, 0, 40, 20),
        rect(0, 0, 40, 20),
        ImagePlane::AboveText,
    );
    add_recolor(&mut scene, 1, channels(|_, value| 255 - value));
    let levels = 4;
    let cube = |index: usize| {
        let value = |value: usize| u8::try_from(value).unwrap_or(u8::MAX);
        [value(index * 4), value(255 - index * 2), value(index)]
    };
    let colors = (0..levels * levels * levels).map(cube).collect();
    add_recolor(&mut scene, 2, Table::Cube { levels, colors });
    scene.surfaces[0].images[0].recolored = vec![
        RecolorArea {
            area: rect(0, 0, 20, 20),
            recolor: RecolorId(1),
        },
        RecolorArea {
            area: rect(20, 0, 10, 20),
            recolor: RecolorId(2),
        },
    ];
    // Split surface above with Dim(0.35), plus another with Tint([20, 40, 90], 0.4).
    add(&mut scene, 2, (48.0, 0.0), 1, vec![Line::default()]);
    scene.surfaces[1].backdrop = Some(BackdropTransform::Dim(0.35));
    add(&mut scene, 3, (48.0, 0.0), 1, vec![Line::default()]);
    scene.surfaces[2].backdrop = Some(BackdropTransform::Tint {
        color: [20, 40, 90],
        amount: 0.4,
    });

    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to 0.0..=255.0 before casting to u8"
    )]
    let to_u8 = |value: f32| value.round().clamp(0.0, 255.0) as u8;
    let apply = |[r, g, b]: [u8; 3]| -> [u8; 3] {
        let dim = |c: u8| to_u8(f32::from(c) * 0.65_f32);
        let tint = |c: u8, t: u8| to_u8(f32::from(c) * 0.6_f32 + f32::from(t) * 0.4_f32);
        [tint(dim(r), 20), tint(dim(g), 40), tint(dim(b), 90)]
    };

    let mut renderer = renderer();
    let pixels = draw(&mut renderer, &mut fonts, &scene);
    let width = scene.size.width as usize;
    for y in 0..20 {
        for x in 0..40 {
            let at = (y as usize * width + x as usize) * 4;
            let [r, g, b, _] = color(x, y);
            let base = match x {
                0..20 => [255 - r, 255 - g, 255 - b],
                20..30 => {
                    let level = |value: u8| usize::from(value) * levels / 256;
                    cube((level(r) * levels + level(g)) * levels + level(b))
                }
                _ => [r, g, b],
            };
            assert_eq!(pixels.rgba[at..at + 3], apply(base), "at {x}, {y}");
        }
    }
}

/// Images scaled up are interpolated between texels; scaled down, they average what they cover.
/// Neither bleeds the color of transparent texels or of texels outside the source.
#[test]
fn images_scaled() {
    let mut fonts = fonts(1.0);
    let mut scene = scene(&fonts, 24, 6, rgb(0x00ef_f1f5));
    add(&mut scene, 1, (0.0, 0.0), 24, Vec::new());
    // Four colors, scaled up 16 times.
    add_image(
        &mut scene,
        1,
        0,
        picture(2, 2, |x, y| match (x, y) {
            (0, 0) => [210, 15, 57, 255],
            (1, 0) => [64, 160, 43, 255],
            (0, 1) => [30, 102, 245, 255],
            _ => [223, 142, 29, 255],
        }),
    );
    place(
        &mut scene,
        1,
        rect(0, 0, 2, 2),
        rect(4, 4, 32, 32),
        ImagePlane::AboveText,
    );
    // One-texel stripes, scaled down to a third and to a fifth: an even gray.
    add_image(
        &mut scene,
        2,
        0,
        picture(96, 96, |x, _| {
            if x % 2 == 0 {
                [0, 0, 0, 255]
            } else {
                [255, 255, 255, 255]
            }
        }),
    );
    place(
        &mut scene,
        2,
        rect(0, 0, 96, 96),
        rect(44, 4, 32, 32),
        ImagePlane::AboveText,
    );
    place(
        &mut scene,
        2,
        rect(0, 0, 96, 96),
        rect(84, 4, 19, 19),
        ImagePlane::AboveText,
    );
    // An opaque square inside transparent white, scaled up: no gray fringe.
    add_image(
        &mut scene,
        3,
        0,
        picture(8, 8, |x, y| {
            if (2..6).contains(&x) && (2..6).contains(&y) {
                [136, 57, 239, 255]
            } else {
                [255, 255, 255, 0]
            }
        }),
    );
    place(
        &mut scene,
        3,
        rect(0, 0, 8, 8),
        rect(112, 4, 40, 40),
        ImagePlane::AboveText,
    );
    // The middle of a picture whose outside is red: none of the red shows.
    add_image(
        &mut scene,
        4,
        0,
        picture(12, 12, |x, y| {
            if (4..8).contains(&x) && (4..8).contains(&y) {
                [4, 165, 229, u8::try_from(x * 40 + 60).unwrap_or(u8::MAX)]
            } else {
                [255, 0, 0, 255]
            }
        }),
    );
    place(
        &mut scene,
        4,
        rect(4, 4, 4, 4),
        rect(160, 4, 30, 30),
        ImagePlane::AboveText,
    );
    place(
        &mut scene,
        4,
        rect(4, 4, 4, 4),
        rect(160, 50, 3, 3),
        ImagePlane::AboveText,
    );

    let mut renderer = renderer();
    let pixels = draw(&mut renderer, &mut fonts, &scene);
    assert_reference("images-scaled", &renderer, &pixels);
}

/// An opaque upper surface (`opacity == 1.0`, full opaque row backgrounds) skips painting occluded
/// lower-surface quads without altering a single pixel, while a surface with a transparent hole
/// leaves the lower surface visible through the hole.
#[test]
fn opaque_upper_surface_occludes_lower_with_exact_pixel_parity() {
    let mut fonts = fonts(1.0);
    let mut base = scene(&fonts, 20, 6, rgb(0x0010_1418));
    let lower_rows: Vec<Line> = (0..6)
        .map(|row| {
            let text = format!("LOWER-ROW-{row:02}-CONTENT");
            Line::default().background(0..20, rgb(0x0024_3040)).regular(
                &mut fonts,
                0,
                &text,
                rgb(0x00ff_d080),
            )
        })
        .collect();
    add(&mut base, 1, (0.0, 0.0), 20, lower_rows);
    let cell = base.metrics.cell;
    let upper_rows: Vec<Line> = (0..4)
        .map(|row| {
            let text = format!("UPPER-{row:02}-OPAQUE");
            Line::default().background(0..14, rgb(0x0030_1828)).regular(
                &mut fonts,
                0,
                &text,
                rgb(0x00e0_f0ff),
            )
        })
        .collect();
    add(
        &mut base,
        2,
        (
            f32::from(u16::try_from(2 * cell.width).unwrap_or(0)),
            f32::from(u16::try_from(cell.height).unwrap_or(0)) - 5.0,
        ),
        14,
        upper_rows,
    );
    base.surfaces[1].clip = tui_lipan_desktop_text::PixelRect {
        origin: PixelOffset {
            x: i32::try_from(2 * cell.width).unwrap_or(0),
            y: i32::try_from(cell.height).unwrap_or(0),
        },
        size: PixelSize {
            width: 14 * cell.width,
            height: 3 * cell.height,
        },
    };

    let mut r_occluded = renderer();
    let occluded = draw(&mut r_occluded, &mut fonts, &base);

    let mut lower_only = scene(&fonts, 20, 6, rgb(0x0010_1418));
    lower_only.surfaces.push(base.surfaces[0].clone());
    let mut r_lower = renderer();
    let lower_px = draw(&mut r_lower, &mut fonts, &lower_only);

    let mut upper_only = scene(&fonts, 20, 6, rgb(0x0010_1418));
    upper_only.surfaces.push(base.surfaces[1].clone());
    let mut r_upper = renderer();
    let upper_px = draw(&mut r_upper, &mut fonts, &upper_only);

    let clip = base.surfaces[1].clip;
    let clip_x = usize::try_from(clip.origin.x).unwrap_or(0);
    let clip_y = usize::try_from(clip.origin.y).unwrap_or(0);
    let clip_r = clip_x + usize::try_from(clip.size.width).unwrap_or(0);
    let clip_b = clip_y + usize::try_from(clip.size.height).unwrap_or(0);
    let w = usize::try_from(base.size.width).unwrap_or(0);
    let h = usize::try_from(base.size.height).unwrap_or(0);
    for y in 0..h {
        for x in 0..w {
            let inside = x >= clip_x && x < clip_r && y >= clip_y && y < clip_b;
            let at = (y * w + x) * 4;
            let expected = if inside {
                &upper_px.rgba[at..at + 4]
            } else {
                &lower_px.rgba[at..at + 4]
            };
            assert_eq!(
                &occluded.rgba[at..at + 4],
                expected,
                "pixel mismatch at ({x}, {y}) inside={inside}"
            );
        }
    }

    // Knock a transparent hole into row 1 of the upper surface: occlusion must not hide lower.
    let mut with_hole = base;
    with_hole.surfaces[1].rows[1].backgrounds.clear();
    with_hole.surfaces[1].rows[1].glyphs.clear();
    let mut r_hole = renderer();
    let hole_px = draw(&mut r_hole, &mut fonts, &with_hole);
    let sample_x = usize::try_from(4 * cell.width).unwrap_or(0);
    let sample_y = usize::try_from(2 * cell.height - 2).unwrap_or(0);
    let at = (sample_y * w + sample_x) * 4;
    assert_eq!(
        &hole_px.rgba[at..at + 4],
        &lower_px.rgba[at..at + 4],
        "transparent row on upper surface must reveal lower surface"
    );
}

/// A translucent window background preserves its alpha across partial redraws without accumulating
/// alpha, keeps explicit opaque cell backgrounds at alpha 255, and keeps glyph strokes opaque.
#[test]
fn translucent_window_background_keeps_text_opaque_and_avoids_partial_redraw_alpha_accumulation() {
    let mut fonts = fonts(1.0);
    let bg = Rgba([30, 34, 48, 180]);
    let cell_bg = Rgba([0x40, 0x60, 0xa0, 180]);
    let mut scene = scene(&fonts, 16, 4, bg);
    let rows = vec![
        Line::default().background(0..16, bg).text(
            &mut fonts,
            0,
            1,
            FaceStyle::Bold,
            "MMMMM",
            rgb(0x00ff_ffff),
        ),
        Line::default().background(0..16, bg),
        Line::default().background(0..16, rgb(0x0040_60a0)).regular(
            &mut fonts,
            0,
            "OPAQUE BAR",
            rgb(0x00ff_ffff),
        ),
        Line::default().background(0..16, cell_bg).text(
            &mut fonts,
            0,
            1,
            FaceStyle::Bold,
            "MMMMM",
            rgb(0x00ff_ffff),
        ),
    ];
    add(&mut scene, 1, (0.0, 0.0), 16, rows);

    let mut r = renderer();
    let first = draw(&mut r, &mut fonts, &scene);
    let w = usize::try_from(scene.size.width).unwrap_or(0);
    let ch = usize::try_from(scene.metrics.cell.height).unwrap_or(0);
    let cw = usize::try_from(scene.metrics.cell.width).unwrap_or(0);
    let assert_cell = |pixels: &Pixels, row: usize, col: usize, expected: Rgba| {
        let at = ((row * ch + ch / 2) * w + col * cw + cw / 2) * 4;
        assert_eq!(pixels.rgba[at + 3], expected.0[3]);
        for c in 0..3 {
            assert!(
                pixels.rgba[at + c].abs_diff(expected.0[c]) <= 1,
                "row {row} channel {c}: got {}, expected {}",
                pixels.rgba[at + c],
                expected.0[c]
            );
        }
    };
    let has_opaque_glyph = |pixels: &Pixels, row: usize| {
        (row * ch..(row + 1) * ch)
            .any(|y| (0..5 * cw).any(|x| pixels.rgba[(y * w + x) * 4 + 3] == 255))
    };

    assert_cell(&first, 1, 4, bg);
    assert!(has_opaque_glyph(&first, 0), "text over bg must stay opaque");
    assert_cell(&first, 2, 12, rgb(0x0040_60a0));
    assert_cell(&first, 3, 12, cell_bg);
    assert!(
        has_opaque_glyph(&first, 3),
        "text over translucent explicit cell bg must stay opaque"
    );

    // Partial redraw of rows 0 and 3 (erasing "MMMMM") must NOT accumulate alpha or leave ghosts.
    scene.surfaces[0].rows[0] = Line::default().background(0..16, bg).0;
    scene.surfaces[0].rows[3] = Line::default().background(0..16, cell_bg).0;
    scene.surfaces[0].damage = tui_lipan_desktop_render::Damage::Rows(vec![0, 3]);
    let after = draw(&mut r, &mut fonts, &scene);
    for row in [0, 3] {
        for y in (row * ch)..((row + 1) * ch) {
            for x in 0..(5 * cw) {
                assert_eq!(
                    after.rgba[(y * w + x) * 4 + 3],
                    180,
                    "partial redraw must replace translucent row {row} cleanly at ({x}, {y})"
                );
            }
        }
    }
}

/// Rounded clip trims a surface's four corners cleanly, soft shadow blurs smoothly outside the
/// casting box, and partial redraws across motion or underlying-cell edits match a fresh full
/// redraw pixel for pixel.
#[test]
fn rounded_clip_and_soft_shadow_match_full_redraw_across_partial_motion() {
    use tui_lipan_desktop_render::{Damage, PixelPoint, SurfaceShadow};

    let mut fonts = fonts(1.0);
    let base_bg = Rgba([220, 224, 232, 255]);
    let card_bg = Rgba([28, 36, 52, 255]);
    let mut scene = scene(&fonts, 30, 12, base_bg);
    add(
        &mut scene,
        1,
        (0.0, 0.0),
        30,
        (0..12)
            .map(|_| Line::default().background(0..30, base_bg))
            .collect(),
    );
    let cw = scene.metrics.cell.width;
    let ch = scene.metrics.cell.height;
    let card_x = 8 * cw;
    let card_y = 3 * ch;
    let card_cols = 12u16;
    let card_rows = 5usize;
    let as_f32 = |v: u32| f32::from(u16::try_from(v).expect("small test pixel"));
    add(
        &mut scene,
        2,
        (as_f32(card_x), as_f32(card_y)),
        card_cols,
        (0..card_rows)
            .map(|_| Line::default().background(0..card_cols, card_bg))
            .collect(),
    );
    scene.surfaces[1].corner_radius = 10.0;
    scene.surfaces[1].shadow = Some(SurfaceShadow {
        offset: PixelPoint { x: 0.0, y: 6.0 },
        blur: 16.0,
        spread: 0.0,
        color: [0, 0, 0],
        opacity: 0.5,
    });

    let mut r = renderer();
    let first = draw(&mut r, &mut fonts, &scene);
    let w = usize::try_from(scene.size.width).unwrap_or(0);
    let px = |buf: &[u8], x: u32, y: u32| -> [u8; 4] {
        let at = (usize::try_from(y).unwrap_or(0) * w + usize::try_from(x).unwrap_or(0)) * 4;
        [buf[at], buf[at + 1], buf[at + 2], buf[at + 3]]
    };

    // Outer top-left corner pixel of the card box is clipped away (must NOT be solid card_bg).
    let corner = px(&first.rgba, card_x, card_y);
    assert!(
        corner[0] > 140,
        "rounded corner pixel must show light background/shadow, got {corner:?}"
    );
    // Card interior pixel is exact opaque card_bg.
    let inside = px(&first.rgba, card_x + 20, card_y + 20);
    assert_eq!(inside, card_bg.0);
    // Below the card bottom edge, shadow visibly darkens base_bg and fades smoothly outward.
    let card_bottom = card_y + u32::try_from(card_rows).unwrap_or(0) * ch;
    let near_shadow = px(&first.rgba, card_x + 30, card_bottom + 3);
    let mid_shadow = px(&first.rgba, card_x + 30, card_bottom + 14);
    let far_clear = px(&first.rgba, card_x + 30, card_bottom + 35);
    assert!(
        near_shadow[0] < mid_shadow[0] && mid_shadow[0] < far_clear[0],
        "shadow must fade monotonically outward: near={near_shadow:?} mid={mid_shadow:?} far={far_clear:?}"
    );
    assert_eq!(far_clear, base_bg.0);

    // Move the shadowed rounded card with Damage::None and verify 0-diff vs fresh full redraw.
    scene.surfaces[0].damage = Damage::None;
    scene.surfaces[1].damage = Damage::None;
    scene.surfaces[1].origin = PixelPoint {
        x: as_f32(card_x + 25),
        y: as_f32(card_y + 12),
    };
    let moved_partial = draw(&mut r, &mut fonts, &scene);
    let mut fresh = renderer();
    let moved_full = draw(&mut fresh, &mut fonts, &scene);
    assert_eq!(
        moved_partial.rgba, moved_full.rgba,
        "moving a rounded shadowed surface must leave zero shadow trails"
    );

    // Edit a lower-surface row inside the shadow halo (outside the card bounds) and verify parity.
    let halo_row = usize::try_from((card_bottom + 14) / ch)
        .unwrap_or(0)
        .min(11);
    let accent = Rgba([200, 120, 110, 255]);
    scene.surfaces[0].rows[halo_row] = Line::default().background(0..30, accent).0;
    scene.surfaces[0].damage = Damage::Rows(vec![u16::try_from(halo_row).unwrap_or(0)]);
    let halo_partial = draw(&mut r, &mut fonts, &scene);
    let mut fresh2 = renderer();
    let halo_full = draw(&mut fresh2, &mut fonts, &scene);
    assert_eq!(
        halo_partial.rgba, halo_full.rgba,
        "editing a lower cell inside the shadow halo must re-blend the shadow identically"
    );
}

/// A shadow clip keeps a surface's shadow off chrome beside its container, like a workbar below
/// a floating pane, and a partial redraw after the clip changes matches a fresh one.
#[test]
fn shadow_clip_keeps_shadow_inside_its_container() {
    use tui_lipan_desktop_render::{Damage, PixelPoint, SurfaceShadow};
    use tui_lipan_desktop_text::{PixelOffset, PixelRect, PixelSize};

    let mut fonts = fonts(1.0);
    let base_bg = Rgba([220, 224, 232, 255]);
    let card_bg = Rgba([28, 36, 52, 255]);
    let mut scene = scene(&fonts, 30, 12, base_bg);
    add(
        &mut scene,
        1,
        (0.0, 0.0),
        30,
        (0..12)
            .map(|_| Line::default().background(0..30, base_bg))
            .collect(),
    );
    let cw = scene.metrics.cell.width;
    let ch = scene.metrics.cell.height;
    let card_x = 8 * cw;
    let card_y = 3 * ch;
    let card_bottom = card_y + 5 * ch;
    let as_f32 = |v: u32| f32::from(u16::try_from(v).expect("small test pixel"));
    add(
        &mut scene,
        2,
        (as_f32(card_x), as_f32(card_y)),
        12,
        (0..5)
            .map(|_| Line::default().background(0..12, card_bg))
            .collect(),
    );
    scene.surfaces[1].shadow = Some(SurfaceShadow {
        offset: PixelPoint { x: 0.0, y: 6.0 },
        blur: 16.0,
        spread: 0.0,
        color: [0, 0, 0],
        opacity: 0.5,
    });
    let container = |bottom: u32| PixelRect {
        origin: PixelOffset::default(),
        size: PixelSize {
            width: scene.size.width,
            height: bottom,
        },
    };
    scene.surfaces[1].shadow_clip = Some(container(card_bottom));

    let mut r = renderer();
    let clipped = draw(&mut r, &mut fonts, &scene);
    let below = Pixels {
        size: scene.size,
        rgba: clipped.rgba.clone(),
    };
    assert_eq!(
        pixel_at(&below, card_x + 30, card_bottom + 3),
        base_bg.0,
        "no shadow past the container"
    );
    assert!(
        pixel_at(&below, card_x - 3, card_y + 2 * ch)[0] < base_bg.0[0],
        "the shadow still falls inside the container"
    );

    scene.surfaces[0].damage = Damage::None;
    scene.surfaces[1].damage = Damage::None;
    scene.surfaces[1].shadow_clip = Some(container(scene.size.height));
    let partial = draw(&mut r, &mut fonts, &scene);
    let mut fresh = renderer();
    let full = draw(&mut fresh, &mut fonts, &scene);
    assert_eq!(
        partial.rgba, full.rgba,
        "widening the clip repaints the shadow"
    );
    assert_ne!(partial.rgba, clipped.rgba);
}

/// A surface whose cells outgrow its visible box, as a pane does while it shrinks, casts its
/// shadow from its chrome box, not from where its old cells reach.
#[test]
fn chrome_box_clips_the_body_and_casts_the_shadow() {
    use tui_lipan_desktop_render::{PixelPoint, SurfaceShadow};
    use tui_lipan_desktop_text::{PixelOffset, PixelRect, PixelSize};

    let mut fonts = fonts(1.0);
    let base_bg = Rgba([220, 224, 232, 255]);
    let card_bg = Rgba([28, 36, 52, 255]);
    let mut scene = scene(&fonts, 30, 12, base_bg);
    add(
        &mut scene,
        1,
        (0.0, 0.0),
        30,
        (0..12)
            .map(|_| Line::default().background(0..30, base_bg))
            .collect(),
    );
    let cw = scene.metrics.cell.width;
    let ch = scene.metrics.cell.height;
    let as_f32 = |v: u32| f32::from(u16::try_from(v).expect("small test pixel"));
    // Twenty columns of cells, of which the clip shows the first eight.
    add(
        &mut scene,
        2,
        (as_f32(2 * cw), as_f32(2 * ch)),
        20,
        (0..6)
            .map(|_| Line::default().background(0..20, card_bg))
            .collect(),
    );
    let shown = PixelRect {
        origin: PixelOffset {
            x: i32::try_from(2 * cw).expect("small"),
            y: i32::try_from(2 * ch).expect("small"),
        },
        size: PixelSize {
            width: 8 * cw,
            height: 6 * ch,
        },
    };
    scene.surfaces[1].clip = shown;
    scene.surfaces[1].shadow = Some(SurfaceShadow {
        offset: PixelPoint { x: 0.0, y: 0.0 },
        blur: 12.0,
        spread: 0.0,
        color: [0, 0, 0],
        opacity: 0.6,
    });
    let beside_old_cells = (16 * cw, 2 * ch - 4);

    let stale = draw(&mut renderer(), &mut fonts, &scene);
    assert!(
        pixel_at(&stale, beside_old_cells.0, beside_old_cells.1)[0] < base_bg.0[0],
        "without a chrome box the shadow follows the cells"
    );

    scene.surfaces[1].chrome_box = Some(shown);
    let followed = draw(&mut renderer(), &mut fonts, &scene);
    assert_eq!(
        pixel_at(&followed, beside_old_cells.0, beside_old_cells.1),
        base_bg.0,
        "no shadow above cells the clip hides"
    );
    assert!(
        pixel_at(&followed, 2 * cw + 4 * cw, 2 * ch - 4)[0] < base_bg.0[0],
        "the shadow falls around the box that is shown"
    );

    // A centered rail leaves half a cell outside the contour, inside the surface clip.
    scene.surfaces[1].clip.size.width += cw / 2;
    let wider = draw(&mut renderer(), &mut fonts, &scene);
    assert!(
        wider.rgba == followed.rgba,
        "the panel background must stop at the rail even without labels or accents"
    );
}

fn pixel_at(pixels: &Pixels, x: u32, y: u32) -> [u8; 4] {
    let w = usize::try_from(pixels.size.width).unwrap_or(0);
    let at = (usize::try_from(y).unwrap_or(0) * w + usize::try_from(x).unwrap_or(0)) * 4;
    [
        pixels.rgba[at],
        pixels.rgba[at + 1],
        pixels.rgba[at + 2],
        pixels.rgba[at + 3],
    ]
}

/// On a translucent window, compositing a layered overlay (opacity < 1.0 or rounded corners)
/// preserves window alpha without double-blending, blocks opaque elements beneath covered cells at
/// full opacity (matching non-layered `Draw::Replace`), keeps text opaque, and leaves pixels
/// outside rounded corners untouched.
#[test]
fn translucent_window_layered_surface_composites_without_alpha_pop() {
    let mut fonts = fonts(1.0);
    let base_bg = Rgba([24, 28, 40, 179]);
    let border = Rgba([220, 40, 40, 255]);
    let modal_bg = Rgba([44, 56, 84, 179]);
    let mut scene = scene(&fonts, 20, 8, base_bg);
    let base_rows = (0..8)
        .map(|_| {
            Line::default()
                .background(0..8, base_bg)
                .background(8..10, border)
                .background(10..20, base_bg)
        })
        .collect();
    add(&mut scene, 1, (0.0, 0.0), 20, base_rows);

    let (cw, ch) = (scene.metrics.cell.width, scene.metrics.cell.height);
    let as_f32 = |v: u32| f32::from(u16::try_from(v).expect("small test pixel"));
    let (modal_x, modal_y, modal_cols, modal_rows) = (4 * cw, 2 * ch, 12u16, 4u32);
    let (modal_right, modal_bottom) = (
        modal_x + u32::from(modal_cols) * cw,
        modal_y + modal_rows * ch,
    );
    let overlay_lines = (0..modal_rows)
        .map(|row| {
            let line = Line::default().background(0..modal_cols, modal_bg);
            if row == 2 {
                line.text(&mut fonts, 1, 1, FaceStyle::Bold, "MMM", rgb(0x00ff_ffff))
            } else {
                line
            }
        })
        .collect();
    add(
        &mut scene,
        2,
        (as_f32(modal_x), as_f32(modal_y)),
        modal_cols,
        overlay_lines,
    );

    let over_base = (6 * cw + cw / 2, 3 * ch + ch / 2);
    let over_border = (9 * cw + cw / 2, 3 * ch + ch / 2);

    // 1. Mid-fade (opacity = 0.5): alpha over translucent base stays ~179 (never double-blended).
    scene.surfaces[1].opacity = 0.5;
    let faded = draw(&mut renderer(), &mut fonts, &scene);
    let faded_px = pixel_at(&faded, over_base.0, over_base.1);
    assert!(faded_px[3].abs_diff(179) <= 1, "got {faded_px:?}");
    assert!(
        faded_px[2] > base_bg.0[2] && faded_px[2] < modal_bg.0[2],
        "got {faded_px:?}"
    );

    // 2. Full opacity with rounded corners (layered) vs non-layered Draw::Replace.
    scene.surfaces[1].opacity = 1.0;
    scene.surfaces[1].corner_radius = 4.0;
    let rounded = draw(&mut renderer(), &mut fonts, &scene);
    scene.surfaces[1].corner_radius = 0.0;
    let non_layered = draw(&mut renderer(), &mut fonts, &scene);

    for (label, (x, y)) in [("base", over_base), ("red border", over_border)] {
        let (got, expected) = (pixel_at(&rounded, x, y), pixel_at(&non_layered, x, y));
        assert_eq!(got[3], modal_bg.0[3], "over {label}: got {got:?}");
        assert!((0..3).all(|c| got[c].abs_diff(modal_bg.0[c]) <= 1));
        assert_eq!(
            got[3], expected[3],
            "over {label}: alpha must match Draw::Replace"
        );
        assert!(
            (0..3).all(|c| got[c].abs_diff(expected[c]) <= 1),
            "over {label}: got {got:?}, expected {expected:?}"
        );
    }

    let mut saw_opaque_text = false;
    for y in (modal_y + 6)..(modal_bottom - 6) {
        for x in (modal_x + 6)..(modal_right - 6) {
            let (got, expected) = (pixel_at(&rounded, x, y), pixel_at(&non_layered, x, y));
            saw_opaque_text |= got[3] == 255;
            assert!(got[3].abs_diff(expected[3]) <= 1, "({x}, {y})");
            assert!((0..3).all(|c| got[c].abs_diff(expected[c]) <= TOLERANCE));
        }
    }
    assert!(saw_opaque_text, "overlay text must remain opaque");

    // 3. Outside the rounded corners (mask == 0): underlying base pixels stay untouched.
    for (x, y) in [
        (modal_x, modal_y),
        (modal_right - 1, modal_y),
        (modal_x, modal_bottom - 1),
        (modal_right - 1, modal_bottom - 1),
    ] {
        assert_eq!(pixel_at(&rounded, x, y), base_bg.0, "corner ({x}, {y})");
    }
}

#[test]
fn zero_alpha_layer_replaces_painted_cells_and_keeps_holes() {
    let mut fonts = fonts(1.0);
    let clear = Rgba([0; 4]);
    let ink = rgb(0x00ff_ffff);
    let mut scene = scene(&fonts, 6, 3, clear);
    let base_rows = (0..3)
        .map(|_| Line::default().background(0..6, ink))
        .collect();
    add(&mut scene, 1, (0.0, 0.0), 6, base_rows);
    let overlay_rows = (0..3)
        .map(|_| Line::default().background(0..4, clear))
        .collect();
    add(&mut scene, 2, (0.0, 0.0), 6, overlay_rows);

    let (cw, ch) = (scene.metrics.cell.width, scene.metrics.cell.height);
    let mut renderer = renderer();
    let square = draw(&mut renderer, &mut fonts, &scene);
    let samples = |pixels: &Pixels| {
        [
            pixel_at(pixels, cw, ch),
            pixel_at(pixels, 5 * cw, ch),
            pixel_at(pixels, 0, 0),
        ]
    };
    assert_eq!(samples(&square), [clear.0, ink.0, clear.0]);

    scene.surfaces[1].corner_radius = 4.0;
    let rounded = draw(&mut renderer, &mut fonts, &scene);
    assert_eq!(samples(&rounded), [clear.0, ink.0, ink.0]);

    scene.surfaces[1].opacity = 0.5;
    let fading = draw(&mut renderer, &mut fonts, &scene);
    let [painted, hole, corner] = samples(&fading);
    assert!(painted[3].abs_diff(128) <= 1, "got {painted:?}");
    assert_eq!(hole, ink.0);
    assert_eq!(corner, ink.0);
}

/// On a translucent window, a fill glyph in the window background's alpha replaces the cell under
/// it by coverage, in a plain surface and in a layered one alike: over a translucent cell it keeps
/// that alpha instead of adding to it, and over an opaque cell it cuts a translucent hole.
#[test]
fn translucent_fill_glyph_replaces_the_background_under_it() {
    let mut fonts = fonts(1.0);
    let window = Rgba([16, 24, 32, 77]);
    let panel = Rgba([28, 36, 46, 77]);
    let accent = rgb(0x0014_8c82);
    let mut scene = scene(&fonts, 4, 2, window);
    let rows = vec![
        Line::default()
            .background(0..4, panel)
            .regular(&mut fonts, 1, "\u{2588}", panel),
        Line::default()
            .background(0..4, accent)
            .regular(&mut fonts, 1, "\u{2588}", window),
    ];
    add(&mut scene, 1, (0.0, 0.0), 4, rows);
    let (cw, ch) = (scene.metrics.cell.width, scene.metrics.cell.height);
    let centre = |row: u32| (cw + cw / 2, row * ch + ch / 2);

    let plain = draw(&mut renderer(), &mut fonts, &scene);
    scene.surfaces[0].corner_radius = 2.0;
    let layered = draw(&mut renderer(), &mut fonts, &scene);
    for (label, pixels) in [("plain", &plain), ("layered", &layered)] {
        for (row, expected) in [(0, panel), (1, window)] {
            let (x, y) = centre(row);
            let got = pixel_at(pixels, x, y);
            assert_eq!(got[3], expected.0[3], "{label} row {row}: {got:?}");
            assert!(
                (0..3).all(|c| got[c].abs_diff(expected.0[c]) <= TOLERANCE),
                "{label} row {row}: got {got:?}, expected {expected:?}"
            );
        }
    }
}

/// Glass mixes with the backgrounds below, in sRGB, wherever they change, and hides the text there.
/// Over a translucent window it mixes the alphas too, and a partial redraw does not add to them.
#[test]
fn glass_mixes_with_backgrounds_below_and_hides_their_text() {
    let mut fonts = fonts(1.0);
    let panel = rgb(0x0014_1e28);
    for (window, left_mix, right_mix) in [
        // 0.8 of the panel and 0.2 of what is below.
        (rgb(0x0000_0000), [66, 24, 32, 255], [16, 74, 82, 255]),
        // The left half keeps the window's alpha: 0.8 * 255 + 0.2 * 100.
        (Rgba([250, 0, 0, 100]), [41, 27, 36, 224], [16, 74, 82, 255]),
    ] {
        let left = if window.0[3] == 255 {
            rgb(0x00fa_0000)
        } else {
            window
        };
        let right = rgb(0x0000_fafa);
        let mut scene = scene(&fonts, 10, 4, window);
        let base = |fonts: &mut Fonts, left: Rgba| {
            (0..4)
                .map(|_| {
                    Line::default()
                        .background(0..5, left)
                        .background(5..10, right)
                        .regular(fonts, 0, "MMMMMMMMMM", rgb(0x00ff_ffff))
                })
                .collect::<Vec<_>>()
        };
        let rows = base(&mut fonts, left);
        add(&mut scene, 1, (0.0, 0.0), 10, rows);
        let rows = (0..2)
            .map(|_| Line::default().glass(0..6, panel, 204))
            .collect();
        let (cw, ch) = (scene.metrics.cell.width, scene.metrics.cell.height);
        // Off the cell grid, so the change below falls inside a cell of the glass.
        let (x, y) = (2 * cw + 3, ch + 5);
        let as_f32 = |v: u32| f32::from(u16::try_from(v).expect("small test pixel"));
        add(&mut scene, 2, (as_f32(x), as_f32(y)), 6, rows);

        for radius in [0.0, 4.0] {
            scene.surfaces[1].corner_radius = radius;
            let mut partial = renderer();
            let pixels = draw(&mut partial, &mut fonts, &scene);
            for py in y + 5..y + 2 * ch - 5 {
                for px in x..x + 6 * cw {
                    let expected = if px < 5 * cw { left_mix } else { right_mix };
                    let got = pixel_at(&pixels, px, py);
                    assert!(
                        (0..4).all(|c| got[c].abs_diff(expected[c]) <= 1),
                        "radius {radius} ({px}, {py}): got {got:?}, expected {expected:?}"
                    );
                }
            }

            let mut changed = scene.clone();
            changed.surfaces[0].rows[1] = base(&mut fonts, right).swap_remove(0).0;
            changed.surfaces[0].damage = Damage::Rows(vec![1]);
            changed.surfaces[1].damage = Damage::None;
            let redrawn = draw(&mut partial, &mut fonts, &changed);
            let full = draw(&mut renderer(), &mut fonts, &changed);
            assert!(redrawn.rgba == full.rgba, "radius {radius}: partial redraw");
        }
    }
}

#[test]
fn glass_mixes_through_glass_and_fading_surfaces_below() {
    let mut fonts = fonts(1.0);
    let mut scene = scene(&fonts, 6, 1, rgb(0x0000_0000));
    let base = Line::default().background(0..6, rgb(0x00fa_0000));
    add(&mut scene, 1, (0.0, 0.0), 6, vec![base]);
    // Half faded over the first two columns: [125, 0, 125].
    let fading = Line::default().background(0..2, rgb(0x0000_00fa));
    add(&mut scene, 2, (0.0, 0.0), 2, vec![fading]);
    scene.surfaces[1].opacity = 0.5;
    let lower = Line::default().glass(0..4, rgb(0x0014_1e28), 204);
    add(&mut scene, 3, (0.0, 0.0), 4, vec![lower]);
    let x = f32::from(u16::try_from(scene.metrics.cell.width * 2).expect("small"));
    let upper = Line::default().glass(0..4, rgb(0x0000_c800), 51);
    add(&mut scene, 4, (x, 0.0), 4, vec![upper]);

    let pixels = draw(&mut renderer(), &mut fonts, &scene);
    for (column, expected) in [
        // 0.8 of the lower panel over the faded color.
        (1, [41, 24, 57, 255]),
        // 0.2 of the upper panel over the lower one's [66, 24, 32].
        (3, [53, 59, 26, 255]),
        // The upper panel over the base alone.
        (5, [200, 40, 0, 255]),
    ] {
        let x = column * scene.metrics.cell.width + scene.metrics.cell.width / 2;
        let got = pixel_at(&pixels, x, scene.metrics.cell.height / 2);
        assert!(
            (0..4).all(|c| got[c].abs_diff(expected[c]) <= 1),
            "column {column}: got {got:?}, expected {expected:?}"
        );
    }
}
