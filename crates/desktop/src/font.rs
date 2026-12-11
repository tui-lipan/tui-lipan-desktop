use tui_lipan::host::{WindowFont, WindowZoom};
use tui_lipan_desktop_text::{
    FontConfig, FontError, FontFeature, FontVariation, Fonts, Hinting, IconSpan, Ligatures,
    LogicalPx, ScaleFactor, SystemFonts,
};

const PIXELS_PER_POINT: f32 = 4.0 / 3.0;

pub(crate) fn font_config(font: WindowFont) -> FontConfig {
    FontConfig {
        families: font.families,
        size: LogicalPx(font.points * PIXELS_PER_POINT),
        ligatures: if font.ligatures {
            Ligatures::On
        } else {
            Ligatures::Off
        },
        features: font
            .features
            .into_iter()
            .map(|(tag, value)| FontFeature { tag, value })
            .collect(),
        variations: font
            .variations
            .into_iter()
            .map(|(axis, value)| FontVariation { axis, value })
            .collect(),
        hinting: if font.hinting {
            Hinting::Light
        } else {
            Hinting::None
        },
        icons: if font.wide_icons {
            IconSpan::NextBlank
        } else {
            IconSpan::OwnCells
        },
        adjust_cell_height: LogicalPx(font.adjust_cell_height),
    }
}

/// A window uses the shared fonts until it changes its base font or zoom.
#[derive(Default)]
pub(crate) struct WindowFonts {
    base: Option<FontConfig>,
    custom: Option<Fonts>,
}

impl WindowFonts {
    pub(crate) fn set_base(
        &mut self,
        config: FontConfig,
        default: &FontConfig,
        shared: &Fonts,
        system_fonts: &SystemFonts,
        scale: ScaleFactor,
    ) -> Result<(bool, Vec<String>), FontError> {
        let current = self.custom.as_ref().unwrap_or(shared);
        let config_changed = self.base.as_ref().unwrap_or(default) != &config;
        let changed = config_changed || !current.uses_system_fonts(system_fonts);
        if changed {
            let mut effective = config.clone();
            if !config_changed {
                effective.size = current.size();
            }
            if &effective == default && shared.uses_system_fonts(system_fonts) {
                self.custom = None;
                self.base = None;
            } else {
                let fonts = if shared.uses_system_fonts(system_fonts) {
                    shared.reconfigured(effective, scale)?
                } else {
                    Fonts::with_system_fonts(effective, scale, system_fonts)?
                };
                self.custom = Some(fonts);
                self.base = Some(config);
            }
        }
        let missing = self
            .custom
            .as_ref()
            .unwrap_or(shared)
            .missing_families()
            .to_vec();
        Ok((changed, missing))
    }

    pub(crate) fn zoom(
        &mut self,
        zoom: WindowZoom,
        default: &FontConfig,
        shared: &Fonts,
        scale: ScaleFactor,
    ) -> Result<bool, FontError> {
        let base = self.base.as_ref().unwrap_or(default);
        let current = self.custom.as_ref().unwrap_or(shared).size();
        let size = match zoom {
            WindowZoom::In => LogicalPx(
                (current.0 + PIXELS_PER_POINT).min(WindowFont::MAX_POINTS * PIXELS_PER_POINT),
            ),
            WindowZoom::Out => LogicalPx(
                (current.0 - PIXELS_PER_POINT).max(WindowFont::MIN_POINTS * PIXELS_PER_POINT),
            ),
            WindowZoom::Reset => base.size,
        };
        if size == current {
            return Ok(false);
        }
        if size == default.size && self.base.is_none() {
            self.custom = None;
        } else if let Some(custom) = &mut self.custom {
            custom.set_size(size, scale)?;
        } else {
            let mut config = base.clone();
            config.size = size;
            self.custom = Some(shared.reconfigured(config, scale)?);
        }
        Ok(true)
    }

    /// The fonts for a window opened from this one: its base font at its size, so the new window
    /// starts zoomed as this one is.
    pub(crate) fn inherited(
        &self,
        default: &FontConfig,
        shared: &Fonts,
        scale: ScaleFactor,
    ) -> Result<Self, FontError> {
        let Some(custom) = &self.custom else {
            return Ok(Self::default());
        };
        let mut config = self.base.clone().unwrap_or_else(|| default.clone());
        config.size = custom.size();
        Ok(Self {
            base: self.base.clone(),
            custom: Some(shared.reconfigured(config, scale)?),
        })
    }

    pub(crate) fn at_scale(
        &mut self,
        scale: ScaleFactor,
        scale_changed: bool,
    ) -> Result<Option<&mut Fonts>, FontError> {
        if scale_changed && let Some(custom) = &mut self.custom {
            custom.set_scale(scale)?;
        }
        Ok(self.custom.as_mut())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A window opened from a zoomed one starts at that zoom; from an unzoomed one, at the default.
    #[test]
    fn a_new_window_starts_at_its_openers_zoom() {
        let default = FontConfig::default();
        let shared = Fonts::with_font_data(
            default.clone(),
            ScaleFactor(1.0),
            [include_bytes!("../../text/tests/fonts/JetBrainsMono-Regular.ttf").to_vec()],
        )
        .expect("embedded font");
        let mut opener = WindowFonts::default();
        let fresh = opener
            .inherited(&default, &shared, ScaleFactor(1.0))
            .unwrap();
        assert!(fresh.custom.is_none());

        opener
            .zoom(WindowZoom::Out, &default, &shared, ScaleFactor(1.0))
            .unwrap();
        let zoomed = opener.custom.as_ref().unwrap().size();
        let mut child = opener
            .inherited(&default, &shared, ScaleFactor(1.0))
            .unwrap();
        let size = child
            .at_scale(ScaleFactor(2.0), true)
            .unwrap()
            .unwrap()
            .size();
        assert_eq!(size, zoomed);
        assert_ne!(size, default.size);
    }
}
