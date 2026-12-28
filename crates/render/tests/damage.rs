//! Partial redraws against full ones. Exact: both come from the same adapter.
#![cfg(target_os = "linux")]
#![allow(clippy::expect_used, reason = "test code")]

mod support;

use support::{
    Line, add, add_image, add_recolor, channels, cursor, draw, fonts, picture, rect, renderer, rgb,
    scene,
};
use tui_lipan_desktop_render::{
    CursorShape, Damage, DecorationKind, ImageId, ImagePlacement, ImagePlane, Outcome, Pixels,
    RecolorArea, RecolorId, Renderer, Rgba, Scene, Skip,
};
use tui_lipan_desktop_text::{Fonts, PixelSize};

/// Draws the whole scene, whatever was drawn before.
fn draw_full(renderer: &mut Renderer, fonts: &mut Fonts, scene: &Scene) -> Pixels {
    let minimized = Scene {
        size: PixelSize::default(),
        ..scene.clone()
    };
    let outcome = renderer.render(&minimized, fonts, || {}).expect("skipped");
    assert_eq!(outcome, Outcome::Skipped(Skip::ZeroSize));
    draw(renderer, fonts, scene)
}

fn line(fonts: &mut Fonts, text: &str, color: Rgba) -> Line {
    Line::default()
        .background(0..6, rgb(0x0031_3244))
        .regular(fonts, 0, text, color)
        .decoration(DecorationKind::CurlyUnderline, 0..9, rgb(0x00f3_8ba8))
}

type Step = (&'static str, fn(&mut Scene, &mut Fonts));

const STEPS: &[Step] = &[
    ("nothing", |_, _| {}),
    (
        "a tall glyph goes, leaving ink in the row above",
        |scene, fonts| {
            scene.surfaces[0].rows[2] = line(fonts, "plain", rgb(0x00a6_e3a1)).0;
            scene.surfaces[0].damage = Damage::Rows(vec![2]);
        },
    ),
    (
        "diagonals come, reaching into both rows beside them",
        |scene, fonts| {
            scene.surfaces[0].rows[3] = line(fonts, "\u{2571}\u{2572}\u{2573}", rgb(0x00f9_e2af)).0;
            scene.surfaces[0].damage = Damage::Rows(vec![3]);
        },
    ),
    ("a row beside diagonals changes", |scene, fonts| {
        scene.surfaces[0].rows[4] = line(fonts, "under", rgb(0x0094_e2d5)).0;
        scene.surfaces[0].damage = Damage::Rows(vec![4]);
    }),
    ("diagonals go", |scene, fonts| {
        scene.surfaces[0].rows[3] = line(fonts, "four", rgb(0x00cd_d6f4)).0;
        scene.surfaces[0].damage = Damage::Rows(vec![3]);
    }),
    ("separate rows", |scene, fonts| {
        for row in [0, 4] {
            scene.surfaces[0].rows[row] = line(fonts, "\u{c5}gj", rgb(0x00fa_b387)).0;
        }
        scene.surfaces[0].damage = Damage::Rows(vec![4, 0]);
    }),
    ("the cursor appears", |scene, _| {
        let block = CursorShape::Block {
            text: rgb(0x0018_1825),
        };
        scene.cursor = Some(cursor(2, 1..2, block, rgb(0x00f5_e0dc)));
    }),
    ("the cursor moves and changes shape", |scene, _| {
        scene.cursor = Some(cursor(3, 4..5, CursorShape::Hollow, rgb(0x00f5_e0dc)));
    }),
    (
        "a background changes under text without one",
        |scene, fonts| {
            scene.surfaces[0].rows[3] = Line::default()
                .background(0..12, rgb(0x00f9_e2af))
                .regular(fonts, 0, "below", rgb(0x0011_111b))
                .0;
            scene.surfaces[0].damage = Damage::Rows(vec![3]);
        },
    ),
    ("an image appears below text", |scene, _| {
        add_image(scene, 1, 0, gradient(0));
        scene.surfaces[0]
            .images
            .push(placement(1, rect(10, 5, 30, 50), ImagePlane::BelowText));
    }),
    (
        "an image appears above the surface's text, scaled",
        |scene, _| {
            add_image(scene, 2, 0, gradient(90));
            let mut over = placement(2, rect(3, 2, 70, 20), ImagePlane::AboveText);
            over.visible = vec![rect(3, 2, 30, 20), rect(50, 12, 23, 10)];
            scene.surfaces[1].images.push(over);
        },
    ),
    ("an image gets new pixels", |scene, _| {
        add_image(scene, 1, 1, gradient(200));
    }),
    ("part of an image is recolored", |scene, _| {
        add_recolor(scene, 1, channels(|_, value| value / 2));
        scene.surfaces[0].images[0].recolored = vec![RecolorArea {
            area: rect(10, 20, 30, 20),
            recolor: RecolorId(1),
        }];
    }),
    ("the recolor changes", |scene, _| {
        scene.recolors.clear();
        add_recolor(
            scene,
            2,
            channels(|channel, value| value ^ [0, 60, 120][channel]),
        );
        scene.surfaces[0].images[0].recolored[0].recolor = RecolorId(2);
    }),
    ("the recolor goes", |scene, _| {
        scene.recolors.clear();
        scene.surfaces[0].images[0].recolored.clear();
    }),
    ("an image moves", |scene, _| {
        scene.surfaces[0].images[0] = placement(1, rect(60, 30, 30, 50), ImagePlane::BelowText);
    }),
    ("less of an image shows", |scene, _| {
        scene.surfaces[0].images[0].visible = vec![rect(60, 30, 30, 12)];
    }),
    ("an image goes", |scene, _| {
        scene.surfaces[0].images.clear();
    }),
    ("overlapping images on the same plane", |scene, _| {
        let images = &mut scene.surfaces[0].images;
        for id in [1, 2] {
            images.push(placement(id, rect(10, 5, 30, 50), ImagePlane::AboveText));
        }
    }),
    ("overlapping images swap", |scene, _| {
        scene.surfaces[0].images.swap(0, 1);
    }),
    ("a translucent image repeats", |scene, _| {
        let images = &mut scene.surfaces[0].images;
        images.push(images[1].clone());
    }),
    ("a surface moves by a fraction", |scene, _| {
        scene.surfaces[1].origin.x += 7.7;
        scene.surfaces[1].origin.y += 3.2;
    }),
    ("a surface fades", |scene, _| {
        scene.surfaces[1].opacity = 0.5;
    }),
    ("a row changes below a faded surface", |scene, fonts| {
        scene.surfaces[0].rows[2] = line(fonts, "again", rgb(0x0089_b4fa)).0;
        scene.surfaces[0].damage = Damage::Rows(vec![2]);
    }),
    ("surfaces swap", |scene, _| scene.surfaces.swap(0, 1)),
    ("a surface goes", |scene, _| {
        scene.surfaces.remove(0);
    }),
    ("the window background changes", |scene, _| {
        scene.background = rgb(0x00ef_f1f5);
    }),
];

/// A translucent picture, 30 by 50.
fn gradient(shift: u8) -> support::Picture {
    picture(30, 50, move |x, y| {
        let level = |value: u32| u8::try_from(value * 5).unwrap_or(u8::MAX);
        [
            level(x).wrapping_add(shift),
            level(y),
            180,
            64 + level(x + y) / 2,
        ]
    })
}

/// All of image `id`, scaled into `dest`.
fn placement(
    id: u64,
    dest: tui_lipan_desktop_text::PixelRect,
    plane: ImagePlane,
) -> ImagePlacement {
    ImagePlacement {
        image: ImageId(id),
        source: rect(0, 0, 30, 50),
        dest,
        visible: vec![dest],
        plane,
        recolored: Vec::new(),
    }
}

#[test]
fn partial_redraws_equal_full_ones() {
    let mut fonts = fonts(1.0);
    let mut scene = scene(&fonts, 13, 6, rgb(0x0018_1825));
    let below = ["one", "two", "\u{c5}\u{c9}j", "four", "five", "six"]
        .map(|text| line(&mut fonts, text, rgb(0x00cd_d6f4)).raised(9));
    add(&mut scene, 1, (0.0, 0.0), 12, below.into());
    let above = ["\u{c5}bove", "glyphs"].map(|text| {
        Line::default()
            .regular(&mut fonts, 0, text, rgb(0x00cb_a6f7))
            .raised(16)
    });
    add(&mut scene, 2, (20.0, 58.0), 6, above.into());

    let mut partial = renderer();
    let mut full = renderer();
    draw(&mut partial, &mut fonts, &scene);
    for (name, change) in STEPS {
        for surface in &mut scene.surfaces {
            surface.damage = Damage::None;
        }
        change(&mut scene, &mut fonts);
        let actual = draw(&mut partial, &mut fonts, &scene);
        let expected = draw_full(&mut full, &mut fonts, &scene);
        assert!(actual == expected, "after: {name}");
    }
    for surface in &mut scene.surfaces {
        surface.damage = Damage::None;
    }
    let idle = partial.render(&scene, &mut fonts, || {}).expect("idle");
    assert_eq!(idle, Outcome::Unchanged);
}

#[test]
fn clipped_rounded_outline_survives_translation_and_is_erased_on_removal() {
    use tui_lipan_desktop_render::{PixelPoint, Primitive, PrimitiveInk};
    let mut fonts = fonts(1.0);
    let mut gpu = renderer();
    let mut scene = scene(&fonts, 8, 3, rgb(0));
    add(&mut scene, 1, (4.0, 3.0), 8, vec![Line::default()]);
    let empty = draw(&mut gpu, &mut fonts, &scene);
    scene.surfaces[0].primitives.push(Primitive {
        clip: rect(0, 0, 20, 20),
        ink: PrimitiveInk::Box {
            origin: PixelPoint::default(),
            width: 30.0,
            height: 20.0,
            radius: 8.0,
            stroke: 2.0,
            color: rgb(0x00ff_ffff),
        },
    });
    let pixels = draw(&mut gpu, &mut fonts, &scene);
    let red = |x: u32, y: u32| pixels.rgba[((y * pixels.size.width + x) * 4) as usize];
    assert_eq!(red(4, 3), 0);
    assert_eq!(red(15, 3), 255);
    assert_eq!(red(15, 6), 0);
    assert_eq!(red(24, 3), 0);
    assert!((1..255).contains(&red(9, 3)));
    scene.surfaces[0].damage = Damage::None;
    scene.surfaces[0].origin.x = 23.0;
    let moved = draw(&mut gpu, &mut fonts, &scene);
    assert_ne!(pixels, moved);
    assert_eq!(moved, draw_full(&mut gpu, &mut fonts, &scene));
    scene.surfaces[0].damage = Damage::Full;
    scene.surfaces[0].primitives.clear();
    assert_eq!(empty, draw(&mut gpu, &mut fonts, &scene));
}

#[test]
fn matching_panel_clip_preserves_the_coverage_of_a_rounded_box() {
    use tui_lipan_desktop_render::{PixelPoint, Primitive, PrimitiveInk};
    let mut fonts = fonts(1.0);
    let mut gpu = renderer();
    let mut scene = scene(&fonts, 8, 3, rgb(0));
    add(
        &mut scene,
        1,
        (4.0, 3.0),
        8,
        vec![Line::default(), Line::default()],
    );
    let panel = &mut scene.surfaces[0];
    panel.chrome_box = Some(rect(6, 8, 32, 24));
    for stroke in [1.0, 0.0] {
        scene.surfaces[0].primitives = vec![Primitive {
            clip: rect(2, 5, 32, 24),
            ink: PrimitiveInk::Box {
                origin: PixelPoint { x: 2.0, y: 5.0 },
                width: 32.0,
                height: 24.0,
                radius: 10.0,
                stroke,
                color: rgb(0x00ff_ffff),
            },
        }];
        scene.surfaces[0].corner_radius = 0.0;
        let direct = draw(&mut gpu, &mut fonts, &scene);
        scene.surfaces[0].corner_radius = 10.0;
        let layered = draw(&mut gpu, &mut fonts, &scene);
        let delta = direct
            .rgba
            .iter()
            .zip(&layered.rgba)
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .expect("nonempty frame");
        assert!(
            delta <= 1,
            "stroke {stroke}, maximum channel difference {delta}"
        );
    }
}

#[test]
fn translucent_native_fills_replace_the_grid_even_in_a_layer() {
    use tui_lipan_desktop_render::{PixelPoint, Primitive, PrimitiveInk};
    let mut fonts = fonts(1.0);
    let mut gpu = renderer();
    let mut scene = scene(&fonts, 5, 2, Rgba([0, 0, 0, 110]));
    add(
        &mut scene,
        1,
        (0.0, 0.0),
        5,
        vec![Line::default().background(0..5, rgb(0xff_0000))],
    );
    add(&mut scene, 2, (0.0, 0.0), 5, vec![Line::default()]);
    scene.surfaces[1].primitives.push(Primitive {
        clip: rect(0, 0, 20, 16),
        ink: PrimitiveInk::Box {
            origin: PixelPoint::default(),
            width: 20.0,
            height: 16.0,
            radius: 6.0,
            stroke: 0.0,
            color: Rgba([0, 0, 0, 110]),
        },
    });
    for radius in [0.0, 2.0] {
        scene.surfaces[1].corner_radius = radius;
        let pixels = draw(&mut gpu, &mut fonts, &scene);
        let alpha = |x: u32, y: u32| pixels.rgba[((y * pixels.size.width + x) * 4 + 3) as usize];
        assert_eq!(alpha(10, 8), 110);
        assert_eq!(alpha(0, 0), 255);
        assert!((111..255).contains(&alpha(3, 0)));
    }
}

#[test]
fn shaped_glyph_uses_its_own_background_for_coverage_correction() {
    use tui_lipan_desktop_render::{Primitive, PrimitiveInk};
    let mut fonts = fonts(1.0);
    let mut gpu = renderer();
    let mut scene = scene(&fonts, 6, 3, rgb(0));
    let label =
        Line::default()
            .background(2..5, rgb(0x00ff_ffff))
            .regular(&mut fonts, 2, "Hi", rgb(0));
    add(&mut scene, 1, (0.0, 0.0), 6, vec![Line::default(), label]);
    let reference = draw(&mut gpu, &mut fonts, &scene);
    let glyphs = std::mem::take(&mut scene.surfaces[0].rows[1].glyphs);
    scene.surfaces[0].primitives.push(Primitive {
        clip: rect(0, 0, scene.size.width, scene.size.height),
        ink: PrimitiveInk::Text {
            row: 1,
            glyphs,
            background: None,
        },
    });
    let pixels = draw(&mut gpu, &mut fonts, &scene);
    assert_eq!(pixels, reference);
}

#[test]
fn exposed_label_survives_rounding_and_keeps_protection_as_the_backdrop_moves() {
    use tui_lipan_desktop_render::{Label, Outline, Primitive, PrimitiveInk};
    let mut fonts = fonts(1.5);
    let paper = rgb(0x00ff_ffff);
    let ink = rgb(0x0011_1111);
    let mut scene = scene(&fonts, 12, 4, paper);
    let cell = scene.metrics.cell;
    let top = i32::try_from(cell.height / 2).expect("half a row");
    add(
        &mut scene,
        1,
        (0., 0.),
        12,
        vec![Line::default().background(0..12, paper)],
    );
    add(
        &mut scene,
        2,
        (0., 0.),
        12,
        vec![
            Line::default().glass(0..12, paper, 160),
            Line::default().background(0..12, paper),
        ],
    );
    let panel = &mut scene.surfaces[1];
    panel.corner_radius = 6.0;
    panel.chrome_box = Some(rect(0, top, 12 * cell.width, cell.height));
    panel.primitives.push(Primitive {
        clip: rect(0, 0, 12 * cell.width, cell.height),
        ink: PrimitiveInk::Label(Label {
            row: 0,
            content: Line::default().regular(&mut fonts, 2, "Header", ink).0,
            background: paper,
            footer: false,
            overlay: true,
            outline: Outline::None,
        }),
    });
    let mut r = renderer();
    let mut protection = tui_lipan_desktop_render::LabelProtection::default();
    protection.resolve(&mut scene);
    let first = draw(&mut r, &mut fonts, &scene);
    let upper = usize::try_from(top).expect("positive") * scene.size.width as usize * 4;
    assert!(first.rgba[..upper].chunks_exact(4).any(|p| p[0] < 50));
    for color in [ink, paper] {
        scene.surfaces[1].corner_radius = 0.0;
        scene.surfaces[1].damage = Damage::None;
        scene.surfaces[0].rows[0].backgrounds[0].color = color;
        scene.surfaces[0].damage = Damage::Rows(vec![0]);
        // Recreate the display list as a resize would.
        if let PrimitiveInk::Label(label) = &mut scene.surfaces[1].primitives[0].ink {
            label.outline = Outline::None;
        }
        protection.resolve(&mut scene);
        let PrimitiveInk::Label(label) = &scene.surfaces[1].primitives[0].ink else {
            panic!("missing label")
        };
        assert_eq!(label.outline, Outline::Normal);
        let partial = draw(&mut r, &mut fonts, &scene);
        assert_eq!(
            &partial.rgba[..4],
            &color.0,
            "square glass corners must not hide the backdrop above the panel"
        );
        if color == ink {
            assert!(partial.rgba[..upper].chunks_exact(4).any(|p| p[0] > 180));
        }
        let full = draw(&mut renderer(), &mut fonts, &scene);
        assert_eq!(partial.rgba, full.rgba);
    }
}
