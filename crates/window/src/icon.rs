use std::fs::File;
use std::io::{Cursor, Read};
use std::path::Path;

use thiserror::Error;
use winit::window::Icon;

const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_SIDE: u32 = 1024;

/// A validated PNG, or on Windows the executable's own icon, for window and application icons.
#[derive(Clone, Debug)]
pub struct WindowIcon {
    pub(crate) native: Icon,
    /// Windows' large icon, for the taskbar and Alt+Tab.
    #[cfg(windows)]
    pub(crate) large: Icon,
    #[cfg(target_os = "macos")]
    pub(crate) encoded: std::sync::Arc<[u8]>,
}

#[derive(Debug, Error)]
pub enum WindowIconError {
    #[error("could not read icon: {0}")]
    Read(#[from] std::io::Error),
    #[error("invalid PNG icon: {0}")]
    Png(#[from] png::DecodingError),
    #[error("icon PNG must fit within 1024 × 1024 pixels and 8 MiB")]
    TooLarge,
    #[error("unsupported PNG icon pixel format")]
    PixelFormat,
    #[error("could not create native icon: {0}")]
    Native(String),
}

impl WindowIcon {
    /// Load a PNG from disk.
    pub fn from_path(path: impl AsRef<Path>) -> Result<Self, WindowIconError> {
        let mut bytes = Vec::new();
        File::open(path)?
            .take(MAX_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        Self::from_png(&bytes)
    }

    /// Load PNG bytes, for example a bundled application icon.
    pub fn from_png(bytes: &[u8]) -> Result<Self, WindowIconError> {
        let (rgba, width, height) = decode(bytes)?;
        let native = Icon::from_rgba(rgba, width, height)
            .map_err(|error| WindowIconError::Native(error.to_string()))?;
        Ok(Self {
            #[cfg(windows)]
            large: native.clone(),
            native,
            #[cfg(target_os = "macos")]
            encoded: bytes.into(),
        })
    }

    /// Load the icon resource `id` embedded in the executable, at the sizes Windows draws in the
    /// title bar and in the taskbar, so each comes from its own image in the icon file.
    #[cfg(windows)]
    pub fn from_resource(id: u16) -> Result<Self, WindowIconError> {
        use winit::dpi::PhysicalSize;
        use winit::platform::windows::IconExtWindows;

        let load = |side: u32| {
            Icon::from_resource(id, Some(PhysicalSize::new(side, side)))
                .map_err(|error| WindowIconError::Native(error.to_string()))
        };
        let (small, large) = crate::chrome::icon_sides();
        Ok(Self {
            native: load(small)?,
            large: load(large)?,
        })
    }
}

fn decode(bytes: &[u8]) -> Result<(Vec<u8>, u32, u32), WindowIconError> {
    if bytes.len() > MAX_BYTES {
        return Err(WindowIconError::TooLarge);
    }
    let mut decoder =
        png::Decoder::new_with_limits(Cursor::new(bytes), png::Limits { bytes: MAX_BYTES });
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info()?;
    let info = reader.info();
    if info.width > MAX_SIDE || info.height > MAX_SIDE {
        return Err(WindowIconError::TooLarge);
    }
    let size = reader
        .output_buffer_size()
        .ok_or(WindowIconError::TooLarge)?;
    let mut data = vec![0; size];
    let frame = reader.next_frame(&mut data)?;
    data.truncate(frame.buffer_size());
    let rgba = match frame.color_type {
        png::ColorType::Rgba => data,
        png::ColorType::Rgb => data
            .chunks_exact(3)
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        png::ColorType::GrayscaleAlpha => data
            .chunks_exact(2)
            .flat_map(|p| [p[0], p[0], p[0], p[1]])
            .collect(),
        png::ColorType::Grayscale => data
            .into_iter()
            .flat_map(|grey| [grey, grey, grey, 255])
            .collect(),
        png::ColorType::Indexed => return Err(WindowIconError::PixelFormat),
    };
    Ok((rgba, frame.width, frame.height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_icon_preserves_alpha_and_rejects_bad_data() {
        let mut png = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png, 2, 1);
            encoder.set_color(png::ColorType::GrayscaleAlpha);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&[70, 255, 17, 0]).unwrap();
        }
        let (rgba, width, height) = decode(&png).unwrap();
        assert_eq!((width, height), (2, 1));
        assert_eq!(rgba, [70, 70, 70, 255, 17, 17, 17, 0]);
        assert!(matches!(decode(b"not a PNG"), Err(WindowIconError::Png(_))));
    }
}
