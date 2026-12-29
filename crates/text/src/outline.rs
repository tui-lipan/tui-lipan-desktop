//! Glyph outlines in pixels, y up from the baseline.
#![allow(
    clippy::cast_possible_truncation,
    reason = "outline coordinates are small and drawn as f32"
)]

use cosmic_text::skrifa::instance::LocationRef;
use cosmic_text::skrifa::outline::{DrawSettings, OutlineGlyphCollection, OutlinePen};
use cosmic_text::skrifa::{GlyphId, prelude::Size};
use swash::zeno::{Command, Point};

use crate::fit::Ink;

/// A scaled outline.
#[derive(Clone, Default)]
pub(crate) struct Outline {
    pub(crate) commands: Vec<Command>,
}

impl Outline {
    pub(crate) fn draw<'a>(
        outlines: &OutlineGlyphCollection<'a>,
        glyph: GlyphId,
        settings: impl Into<DrawSettings<'a>>,
    ) -> Option<Self> {
        let mut outline = Self::default();
        outlines.get(glyph)?.draw(settings, &mut outline).ok()?;
        Some(outline)
    }

    /// The exact bounds, or `None` when there is nothing to see.
    pub(crate) fn ink(&self) -> Option<Ink> {
        let mut bounds = Bounds::default();
        let mut from = Point::default();
        for command in &self.commands {
            match *command {
                Command::MoveTo(to) | Command::LineTo(to) => {
                    bounds.add(to);
                    from = to;
                }
                Command::QuadTo(control, to) => {
                    bounds.add_curve(from, control, control, to, Degree::Quadratic);
                    from = to;
                }
                Command::CurveTo(a, b, to) => {
                    bounds.add_curve(from, a, b, to, Degree::Cubic);
                    from = to;
                }
                Command::Close => {}
            }
        }
        bounds.ink()
    }

    /// Moves and scales so that what filled `from` fills `to`.
    pub(crate) fn remap(&mut self, from: Ink, to: Ink) {
        let scale_x = to.width / from.width;
        let scale_y = to.height / from.height;
        self.map(|point| {
            Point::new(
                ((f64::from(point.x) - from.x) * scale_x + to.x) as f32,
                ((f64::from(point.y) - from.y) * scale_y + to.y) as f32,
            )
        });
    }

    /// Slants to the right, `skew` pixels per pixel of height.
    pub(crate) fn skew(&mut self, skew: f32) {
        self.map(|point| Point::new(point.x + point.y * skew, point.y));
    }

    pub(crate) fn stretch(&mut self, factor: f32) {
        self.map(|point| Point::new(point.x * factor, point.y));
    }

    pub(crate) fn shift(&mut self, x: f32) {
        self.map(|point| Point::new(point.x + x, point.y));
    }

    fn map(&mut self, apply: impl Fn(Point) -> Point) {
        for command in &mut self.commands {
            match command {
                Command::MoveTo(to) | Command::LineTo(to) => *to = apply(*to),
                Command::QuadTo(a, to) => {
                    *a = apply(*a);
                    *to = apply(*to);
                }
                Command::CurveTo(a, b, to) => {
                    *a = apply(*a);
                    *b = apply(*b);
                    *to = apply(*to);
                }
                Command::Close => {}
            }
        }
    }
}

impl OutlinePen for Outline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.commands.push(Command::MoveTo(Point::new(x, y)));
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.commands.push(Command::LineTo(Point::new(x, y)));
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.commands
            .push(Command::QuadTo(Point::new(cx0, cy0), Point::new(x, y)));
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.commands.push(Command::CurveTo(
            Point::new(cx0, cy0),
            Point::new(cx1, cy1),
            Point::new(x, y),
        ));
    }

    fn close(&mut self) {
        self.commands.push(Command::Close);
    }
}

/// A glyph's bounds in font units.
pub(crate) fn bounds(
    outlines: &OutlineGlyphCollection<'_>,
    glyph: GlyphId,
    location: LocationRef<'_>,
) -> Option<Ink> {
    let settings = DrawSettings::unhinted(Size::unscaled(), location);
    Outline::draw(outlines, glyph, settings)?.ink()
}

#[derive(Clone, Copy)]
enum Degree {
    Quadratic,
    Cubic,
}

#[derive(Default)]
struct Bounds {
    x: Option<(f64, f64)>,
    y: Option<(f64, f64)>,
}

impl Bounds {
    fn add(&mut self, point: Point) {
        include(&mut self.x, f64::from(point.x));
        include(&mut self.y, f64::from(point.y));
    }

    fn add_curve(&mut self, from: Point, a: Point, b: Point, to: Point, degree: Degree) {
        self.add(to);
        let x = [from.x, a.x, b.x, to.x].map(f64::from);
        let y = [from.y, a.y, b.y, to.y].map(f64::from);
        for value in extrema(x, degree) {
            include(&mut self.x, value);
        }
        for value in extrema(y, degree) {
            include(&mut self.y, value);
        }
    }

    fn ink(&self) -> Option<Ink> {
        let (left, right) = self.x?;
        let (bottom, top) = self.y?;
        (right > left && top > bottom).then_some(Ink {
            x: left,
            y: bottom,
            width: right - left,
            height: top - bottom,
        })
    }
}

fn include(range: &mut Option<(f64, f64)>, value: f64) {
    *range = Some(match *range {
        Some((low, high)) => (low.min(value), high.max(value)),
        None => (value, value),
    });
}

/// The values of a curve where its derivative is zero. A quadratic repeats its control point.
fn extrema([p0, p1, p2, p3]: [f64; 4], degree: Degree) -> impl Iterator<Item = f64> {
    let (roots, quadratic) = match degree {
        Degree::Quadratic => {
            let divisor = p0 - 2.0 * p1 + p3;
            ([(p0 - p1) / divisor, f64::NAN], true)
        }
        Degree::Cubic => {
            let a = p3 - 3.0 * p2 + 3.0 * p1 - p0;
            let b = 2.0 * (p2 - 2.0 * p1 + p0);
            let c = p1 - p0;
            if a.abs() < 1e-9 {
                ([-c / b, f64::NAN], false)
            } else {
                let root = (b * b - 4.0 * a * c).sqrt();
                ([(-b + root) / (2.0 * a), (-b - root) / (2.0 * a)], false)
            }
        }
    };
    roots
        .into_iter()
        .filter(|t| *t > 0.0 && *t < 1.0)
        .map(move |t| {
            let s = 1.0 - t;
            if quadratic {
                s * s * p0 + 2.0 * s * t * p1 + t * t * p3
            } else {
                s * s * s * p0 + 3.0 * s * s * t * p1 + 3.0 * s * t * t * p2 + t * t * t * p3
            }
        })
}
