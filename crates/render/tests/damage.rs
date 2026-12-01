//! Partial redraws against full ones. Exact: both come from the same adapter.
#![cfg(target_os = "linux")]
#![allow(clippy::expect_used, reason = "test code")]

mod support;

use support::{Line, add, cursor, draw, fonts, renderer, rgb, scene};
use tui_lipan_desktop_render::{
    CursorShape, Damage, DecorationKind, Outcome, Pixels, Renderer, Rgba, Scene, Skip,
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
