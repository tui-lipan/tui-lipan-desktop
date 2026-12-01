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

use support::{Line, add, cursor, draw, fonts, renderer, rgb, scene};
use tui_lipan_desktop_render::{Cursor, CursorShape, DecorationKind, Pixels, Renderer, Rgba};
use tui_lipan_desktop_text::{FaceStyle, PixelOffset, PixelRect, PixelSize};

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
