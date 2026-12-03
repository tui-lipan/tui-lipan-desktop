use tui_lipan::host::{WindowFont, WindowZoom};
use tui_lipan_desktop_text::{
    FontConfig, FontError, FontFeature, FontVariation, Fonts, Hinting, IconSpan, Ligatures,
    LogicalPx, ScaleFactor,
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
        scale: ScaleFactor,
    ) -> Result<(bool, Vec<String>), FontError> {
        let changed = self.base.as_ref().unwrap_or(default) != &config;
        if changed {
            if &config == default {
                self.custom = None;
                self.base = None;
            } else {
                self.custom = Some(shared.reconfigured(config.clone(), scale)?);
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
