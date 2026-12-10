//! Dragging out of a window, independent of the platform: the offered types, the data sent ahead,
//! the drag images, and the writers that answer a drop target's requests.

use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::sync::Arc;
use std::sync::mpsc::{Sender, channel};

use tui_lipan::dnd::{DndError, DragImageFormat, DropOperations, ErrorCode};
use tui_lipan::host::HostWindowId;

/// The most data an app may send ahead for one type, as the protocol's floor.
const MAX_SENT: usize = 64 * 1024 * 1024;
/// The largest drag image, in pixels a side.
const MAX_IMAGE_SIDE: u32 = 4096;

/// A drag image: straight-alpha sRGB RGBA rows, top to bottom.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Image {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) pixels: Vec<u8>,
}

impl Image {
    /// Decode an image the app sent, or `None` when it cannot be shown.
    pub(crate) fn decode(
        format: DragImageFormat,
        width: u32,
        height: u32,
        bytes: &[u8],
    ) -> Option<Self> {
        let (width, height, pixels) = match format {
            DragImageFormat::Rgba => (width, height, bytes.to_vec()),
            DragImageFormat::Rgb => (
                width,
                height,
                bytes
                    .chunks_exact(3)
                    .flat_map(|rgb| [rgb[0], rgb[1], rgb[2], 255])
                    .collect(),
            ),
            DragImageFormat::Png => decode_png(bytes)?,
            // Text is drawn by the desktop crate, which has the fonts, before it gets here.
            DragImageFormat::Text => return None,
        };
        let expected = u64::from(width) * u64::from(height) * 4;
        (width > 0
            && height > 0
            && width <= MAX_IMAGE_SIDE
            && height <= MAX_IMAGE_SIDE
            && pixels.len() as u64 == expected)
            .then_some(Self {
                width,
                height,
                pixels,
            })
    }
}

fn decode_png(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let info = reader.info();
    if info.width > MAX_IMAGE_SIDE || info.height > MAX_IMAGE_SIDE {
        return None;
    }
    let mut buffer = vec![0; reader.output_buffer_size()?];
    let frame = reader.next_frame(&mut buffer).ok()?;
    buffer.truncate(frame.buffer_size());
    let pixels = match frame.color_type {
        png::ColorType::Rgba => buffer,
        png::ColorType::Rgb => buffer
            .chunks_exact(3)
            .flat_map(|rgb| [rgb[0], rgb[1], rgb[2], 255])
            .collect(),
        png::ColorType::GrayscaleAlpha => buffer
            .chunks_exact(2)
            .flat_map(|ga| [ga[0], ga[0], ga[0], ga[1]])
            .collect(),
        png::ColorType::Grayscale => buffer.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::Indexed => return None,
    };
    Some((frame.width, frame.height, pixels))
}

/// What the native drag reported.
pub(crate) enum SourceReport {
    /// The target under the pointer would take this type, or none.
    #[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
    Accepted(Option<String>),
    /// The target would do this.
    Action(tui_lipan::dnd::DropOperation),
    /// The target wants this type, written to `sink`.
    #[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
    Send {
        mime: String,
        sink: Box<dyn Write + Send>,
    },
    /// The user dropped on a target that accepted.
    Dropped,
    /// The target finished with the drop.
    Finished,
    /// The user canceled the drag.
    #[cfg_attr(all(unix, not(target_os = "macos")), allow(dead_code))]
    Cancelled,
    /// The drag ended without a target taking it.
    Refused,
}

/// An image the app is still sending.
struct Partial {
    format: DragImageFormat,
    width: u32,
    height: u32,
    bytes: Vec<u8>,
}

/// A drag the app offered, and once started, the one under way.
pub(crate) struct Source {
    pub(crate) window: HostWindowId,
    pub(crate) started: bool,
    pub(crate) operations: DropOperations,
    pub(crate) mimes: Vec<Arc<str>>,
    /// Data sent ahead per type, and whether it is complete.
    sent: Vec<(Vec<u8>, bool)>,
    /// Images by their one-based number less one; `None` while incomplete or unusable.
    images: Vec<Option<Image>>,
    partial: Option<(usize, Partial)>,
    /// Requests the app is answering, oldest first, per type.
    requests: HashMap<u32, VecDeque<Sender<Option<Vec<u8>>>>>,
}

impl Source {
    pub(crate) fn new(
        window: HostWindowId,
        operations: DropOperations,
        mimes: Vec<Arc<str>>,
    ) -> Self {
        Self {
            window,
            started: false,
            operations,
            sent: vec![(Vec::new(), false); mimes.len()],
            mimes,
            images: Vec::new(),
            partial: None,
            requests: HashMap::new(),
        }
    }

    /// Data sent ahead for the type at zero-based `index`.
    pub(crate) fn present_data(
        &mut self,
        index: u32,
        bytes: &[u8],
        end: bool,
    ) -> Result<(), DndError> {
        let (data, complete) = self
            .sent
            .get_mut(index as usize)
            .ok_or_else(|| DndError::new(ErrorCode::NotFound))?;
        if data.len() + bytes.len() > MAX_SENT {
            return Err(DndError::new(ErrorCode::TooBig));
        }
        data.extend_from_slice(bytes);
        *complete |= end;
        Ok(())
    }

    /// Part of image number `image`, one-based.
    pub(crate) fn present_image(
        &mut self,
        image: u32,
        format: DragImageFormat,
        size: (u32, u32),
        bytes: &[u8],
        end: bool,
    ) {
        let Some(at) = (image as usize).checked_sub(1) else {
            return;
        };
        let partial = match self.partial.take() {
            Some((number, partial)) if number == at => partial,
            _ => Partial {
                format,
                width: size.0,
                height: size.1,
                bytes: Vec::new(),
            },
        };
        let mut partial = partial;
        if partial.bytes.len() + bytes.len() > MAX_SENT {
            return;
        }
        partial.bytes.extend_from_slice(bytes);
        if !end {
            self.partial = Some((at, partial));
            return;
        }
        if self.images.len() <= at {
            self.images.resize(at + 1, None);
        }
        self.images[at] = Image::decode(
            partial.format,
            partial.width,
            partial.height,
            &partial.bytes,
        );
    }

    /// The image at zero-based `index`, if there is a usable one.
    pub(crate) fn image(&self, index: usize) -> Option<&Image> {
        self.images.get(index).and_then(Option::as_ref)
    }

    /// The data sent ahead in full for the type at zero-based `index`.
    #[cfg_attr(all(unix, not(target_os = "macos")), allow(dead_code))]
    pub(crate) fn sent(&self, index: usize) -> Option<&[u8]> {
        match self.sent.get(index) {
            Some((data, true)) => Some(data),
            _ => None,
        }
    }

    /// The zero-based index of `mime` among the offered types.
    pub(crate) fn index_of(&self, mime: &str) -> Option<u32> {
        self.mimes
            .iter()
            .position(|offered| &**offered == mime)
            .and_then(|at| u32::try_from(at).ok())
    }

    /// A target wants the type at `index`. Data sent ahead is written at once and `true` is
    /// returned; otherwise the app is asked, and its answer goes to `sink`.
    pub(crate) fn send(&mut self, index: u32, sink: Box<dyn Write + Send>) -> bool {
        let (sender, receiver) = channel::<Option<Vec<u8>>>();
        if let Some((data, true)) = self.sent.get(index as usize) {
            let _ = sender.send(Some(data.clone()));
            drop(sender);
            spawn_writer(sink, receiver);
            return true;
        }
        self.requests.entry(index).or_default().push_back(sender);
        spawn_writer(sink, receiver);
        false
    }

    /// The app's answer to the oldest request for the type at `index`.
    pub(crate) fn answer(&mut self, index: u32, bytes: Vec<u8>, end: bool) {
        let Some(queue) = self.requests.get_mut(&index) else {
            return;
        };
        if let Some(front) = queue.front()
            && !bytes.is_empty()
            && front.send(Some(bytes)).is_err()
        {
            // The target stopped reading; the rest of this answer has nowhere to go.
            queue.pop_front();
            return;
        }
        if end && let Some(front) = queue.pop_front() {
            let _ = front.send(None);
        }
    }

    /// The app could not produce the type at `index`: the oldest request for it ends unanswered.
    pub(crate) fn refuse(&mut self, index: u32) {
        if let Some(queue) = self.requests.get_mut(&index) {
            // Dropping the sender closes the pipe; the target sees the data end.
            queue.pop_front();
        }
    }
}

/// Write what arrives to `sink` off the UI thread, until the end or the sender goes away.
fn spawn_writer(
    mut sink: Box<dyn Write + Send>,
    chunks: std::sync::mpsc::Receiver<Option<Vec<u8>>>,
) {
    let _ = std::thread::Builder::new()
        .name("drag-write".into())
        .spawn(move || {
            while let Ok(Some(bytes)) = chunks.recv() {
                if sink.write_all(&bytes).is_err() {
                    return;
                }
            }
            let _ = sink.flush();
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn images_decode_to_rgba_and_refuse_what_does_not_fill_their_size() {
        let rgb = Image::decode(DragImageFormat::Rgb, 1, 1, &[1, 2, 3]);
        assert_eq!(rgb.map(|image| image.pixels), Some(vec![1, 2, 3, 255]));
        assert_eq!(Image::decode(DragImageFormat::Rgba, 2, 1, &[0; 4]), None);

        let mut png = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png, 1, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&[9, 8, 7, 6]).unwrap();
        }
        let decoded = Image::decode(DragImageFormat::Png, 0, 0, &png);
        assert_eq!(decoded.map(|image| image.pixels), Some(vec![9, 8, 7, 6]));
    }
}
