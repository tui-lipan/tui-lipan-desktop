//! Outlines taken apart into closed contours.

use swash::zeno::{Command, Point};

use crate::outline::Outline;

#[derive(Clone)]
pub(super) struct Contour {
    pub(super) commands: Vec<Command>,
}

/// The box around a contour's points, control points included.
#[derive(Debug, Clone, Copy)]
pub(super) struct Extent {
    pub(super) left: f32,
    pub(super) right: f32,
    pub(super) bottom: f32,
    pub(super) top: f32,
}

pub(super) fn split(outline: Outline) -> Vec<Contour> {
    let mut contours: Vec<Contour> = Vec::new();
    for command in outline.commands {
        match contours.last_mut() {
            Some(contour) if !matches!(command, Command::MoveTo(_)) => {
                contour.commands.push(command);
            }
            _ => contours.push(Contour {
                commands: vec![command],
            }),
        }
    }
    contours
}

pub(super) fn join(contours: Vec<Contour>) -> Outline {
    Outline {
        commands: contours
            .into_iter()
            .flat_map(|contour| contour.commands)
            .collect(),
    }
}

impl Contour {
    pub(super) fn extent(&self) -> Extent {
        let mut extent = Extent {
            left: f32::INFINITY,
            right: f32::NEG_INFINITY,
            bottom: f32::INFINITY,
            top: f32::NEG_INFINITY,
        };
        for point in self.commands.iter().flat_map(points) {
            extent.left = extent.left.min(point.x);
            extent.right = extent.right.max(point.x);
            extent.bottom = extent.bottom.min(point.y);
            extent.top = extent.top.max(point.y);
        }
        extent
    }

    pub(super) fn heights(&self) -> impl Iterator<Item = f32> {
        self.commands.iter().flat_map(points).map(|point| point.y)
    }

    pub(super) fn map_heights(&mut self, apply: impl Fn(f32) -> f32) {
        for command in &mut self.commands {
            match command {
                Command::MoveTo(a) | Command::LineTo(a) => a.y = apply(a.y),
                Command::QuadTo(a, b) => {
                    a.y = apply(a.y);
                    b.y = apply(b.y);
                }
                Command::CurveTo(a, b, c) => {
                    a.y = apply(a.y);
                    b.y = apply(b.y);
                    c.y = apply(c.y);
                }
                Command::Close => {}
            }
        }
    }
}

impl Extent {
    pub(super) fn height(self) -> f32 {
        self.top - self.bottom
    }
}

fn points(command: &Command) -> impl Iterator<Item = Point> + use<> {
    let points = match *command {
        Command::MoveTo(a) | Command::LineTo(a) => [Some(a), None, None],
        Command::QuadTo(a, b) => [Some(a), Some(b), None],
        Command::CurveTo(a, b, c) => [Some(a), Some(b), Some(c)],
        Command::Close => [None, None, None],
    };
    points.into_iter().flatten()
}
