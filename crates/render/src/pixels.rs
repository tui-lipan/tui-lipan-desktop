//! Finished pixels on the CPU.

use tui_lipan_desktop_text::PixelSize;

use crate::{error::RenderError, gpu::Gpu};

/// A drawn scene: opaque sRGB RGBA, rows tightly packed, top to bottom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pixels {
    pub size: PixelSize,
    pub rgba: Vec<u8>,
}

impl Pixels {
    /// The pixels as a PNG file.
    pub fn to_png(&self) -> Result<Vec<u8>, png::EncodingError> {
        let mut file = Vec::new();
        let mut encoder = png::Encoder::new(&mut file, self.size.width, self.size.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&self.rgba)?;
        writer.finish()?;
        Ok(file)
    }
}

/// Reads back the target.
pub(crate) fn read(gpu: &Gpu) -> Result<Pixels, RenderError> {
    let target = gpu.target.as_ref().ok_or(RenderError::NothingDrawn)?;
    let size = target.size;
    let row = size.width * 4;
    let pitch = row.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("read back"),
        size: u64::from(pitch) * u64::from(size.height),
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("read back"),
        });
    encoder.copy_texture_to_buffer(
        target.texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(pitch),
                rows_per_image: None,
            },
        },
        target.texture.size(),
    );
    gpu.queue.submit([encoder.finish()]);

    let failed = |error: &dyn std::fmt::Display| RenderError::ReadBack(error.to_string());
    let slice = buffer.slice(..);
    let (send, mapped) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |result| {
        let _ = send.send(result);
    });
    let polled = gpu.device.poll(wgpu::PollType::wait_indefinitely());
    gpu.check()?;
    polled.map_err(|error| failed(&error))?;
    mapped
        .recv()
        .map_err(|error| failed(&error))?
        .map_err(|error| failed(&error))?;
    let data = slice.get_mapped_range().map_err(|error| failed(&error))?;
    let rgba = data
        .chunks_exact(pitch as usize)
        .flat_map(|line| line[..row as usize].iter().copied())
        .collect();
    Ok(Pixels { size, rgba })
}
