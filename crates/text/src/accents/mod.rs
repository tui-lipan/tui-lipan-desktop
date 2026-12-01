//! Fitting letters with marks to the pixel grid as `FreeType` 2.14 and later do.
//!
//! skrifa's autohinter predates three rules, which are applied here to what it returns:
//!
//! - [`separate`]: a mark keeps a pixel's distance from its letter.
//! - [`attached`]: a mark grown onto a letter, such as an ogonek, does not change the letter.
//! - [`tilde`]: a tilde keeps its wave instead of being flattened.
//!
//! All lengths are in pixels, y up.

mod attached;
mod contour;
mod recipe;
mod separate;
mod tilde;

use contour::{join, split};
pub(crate) use recipe::{Recipe, recipes};

use crate::outline::Outline;

/// A glyph drawn both ways, at one size.
pub(crate) struct Drawn {
    pub(crate) plain: Outline,
    pub(crate) hinted: Outline,
}

/// How hinting scales a face vertically, so that lowercase letters are whole pixels tall.
#[derive(Debug, Clone, Copy)]
pub(crate) struct VerticalScale {
    factor: f32,
    x_height: f32,
}

impl VerticalScale {
    /// From the height of lowercase letters with their overshoot, and the size of the em.
    pub(crate) fn new(overshoot: f32, em: f32) -> Self {
        // Hinting measures in 64ths of a pixel.
        let overshoot = (overshoot * 64.0).round() / 64.0;
        let fitted = (overshoot + 40.0 / 64.0).floor();
        let factor = fitted / overshoot;
        if fitted < 1.0 || !factor.is_finite() || em * (factor - 1.0).abs() >= 2.0 {
            return Self {
                factor: 1.0,
                x_height: overshoot,
            };
        }
        Self {
            factor,
            x_height: fitted,
        }
    }
}

impl Recipe {
    /// Corrects a hinted glyph. `letter` is the bare letter, where the recipe asks for it.
    pub(crate) fn apply(
        &self,
        glyph: Drawn,
        letter: Option<Drawn>,
        scale: VerticalScale,
    ) -> Outline {
        let plain = split(glyph.plain);
        let mut contours = split(glyph.hinted);
        if plain.len() == contours.len() {
            if let Some(letter) = letter {
                attached::refit(&mut contours, &plain, &letter, scale);
            }
            if self.tilde {
                tilde::refit(&mut contours, &plain, scale);
            }
        }
        separate::apart(&mut contours, self, scale);
        join(contours)
    }
}
