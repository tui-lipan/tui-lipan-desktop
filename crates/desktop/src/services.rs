use std::cell::RefCell;
use std::io::Cursor;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use tui_lipan::dnd::{
    DataTarget, DndError, ErrorCode, ProgramCommand, TaggedCommand, TaggedEvent, TerminalEvent,
    file_uri, format_uri_list,
};
use tui_lipan::host::{
    HostEvent, HostServices, Notification as HostNotification, ServiceError as HostServiceError,
    ServiceResult,
};
use tui_lipan::style::{
    ColorScheme as HostColorScheme, HostTerminalColors, PointerShape, Rect as CellRect,
};
use tui_lipan::{
    ClipboardContent as LipanClipboardContent, ClipboardError, ClipboardOperation,
    ClipboardProvider, ImageContent, ImageFormat,
};
use tui_lipan_desktop_window::{
    Attention, ClipboardContent, ClipboardFormat, ClipboardImage, ClipboardSelection,
    ClipboardService, ColorScheme, DragDropSupport, Notification, NotificationTimeout,
    NotificationUrgency, PhysicalRect, PointerCursor, ServiceError as WindowServiceError,
    WindowServices,
};

use crate::palette::Palette;

/// Actions requested by `HostedApp` through `HostServices` and flushed to `WindowServices`.
#[derive(Clone, Debug, PartialEq, Eq)]
enum WindowAction {
    SetTitle(String),
    SetPointer(PointerCursor),
    SetCaretArea(Option<CellRect>),
    Notify(Notification),
    OpenUrl(String),
    RingBell,
}

struct BridgeState {
    clipboard: Option<Arc<ClipboardService>>,
    color_scheme: Option<ColorScheme>,
    palette: HostTerminalColors,
    drag_drop_support: DragDropSupport,
    dropped_files: Option<Vec<PathBuf>>,
    actions: Vec<WindowAction>,
    synthetic_events: Vec<HostEvent>,
}

/// Event-loop-thread bridge between `tui_lipan::host::HostServices` (owned by `HostedApp`) and
/// `tui_lipan_desktop_window::WindowServices` (borrowed during `WindowApp` callbacks).
#[derive(Clone)]
pub(crate) struct ServiceBridge {
    state: Rc<RefCell<BridgeState>>,
}

impl ServiceBridge {
    pub(crate) fn new(
        clipboard: Option<Arc<ClipboardService>>,
        color_scheme: Option<ColorScheme>,
        palette: &Palette,
        drag_drop_support: DragDropSupport,
    ) -> Self {
        Self {
            state: Rc::new(RefCell::new(BridgeState {
                clipboard,
                color_scheme,
                palette: palette.to_host_colors(),
                drag_drop_support,
                dropped_files: None,
                actions: Vec::new(),
                synthetic_events: Vec::new(),
            })),
        }
    }

    pub(crate) fn host_services(&self) -> DesktopHostServices {
        DesktopHostServices {
            state: Rc::clone(&self.state),
        }
    }

    pub(crate) fn set_color_scheme(&self, scheme: Option<ColorScheme>) {
        self.state.borrow_mut().color_scheme = scheme;
    }

    pub(crate) fn set_palette(&self, palette: &Palette) {
        self.state.borrow_mut().palette = palette.to_host_colors();
    }

    pub(crate) fn set_dropped_files(&self, files: Vec<PathBuf>) {
        self.state.borrow_mut().dropped_files = Some(files);
    }

    pub(crate) fn take_synthetic_events(&self) -> Vec<HostEvent> {
        std::mem::take(&mut self.state.borrow_mut().synthetic_events)
    }

    /// Applies queued host service actions onto the active native window.
    pub(crate) fn flush(&self, window: &mut WindowServices<'_>, cell_pixels: [u32; 2]) {
        let actions = std::mem::take(&mut self.state.borrow_mut().actions);
        for action in actions {
            match action {
                WindowAction::SetTitle(title) => window.set_title(&title),
                WindowAction::SetPointer(cursor) => window.set_pointer(cursor),
                WindowAction::SetCaretArea(Some(area)) => {
                    window.set_ime_allowed(true);
                    window.set_ime_caret(caret_rect_to_physical(area, cell_pixels));
                }
                WindowAction::SetCaretArea(None) => {
                    window.set_ime_allowed(false);
                }
                WindowAction::Notify(notification) => {
                    let _ = window.notifications().send(notification);
                }
                WindowAction::OpenUrl(url) => {
                    let _ = window.urls().open(&url);
                }
                WindowAction::RingBell => {
                    window.request_attention(Some(Attention::Informational));
                }
            }
        }
    }
}

/// `tui_lipan::host::HostServices` implementation backed by [`ServiceBridge`].
pub(crate) struct DesktopHostServices {
    state: Rc<RefCell<BridgeState>>,
}

impl HostServices for DesktopHostServices {
    fn clipboard(&mut self) -> Option<Box<dyn ClipboardProvider>> {
        let clipboard = self.state.borrow().clipboard.clone()?;
        Some(Box::new(DesktopClipboard::new(clipboard)))
    }

    fn set_title(&mut self, title: &str) -> ServiceResult {
        self.state
            .borrow_mut()
            .actions
            .push(WindowAction::SetTitle(title.to_owned()));
        Ok(())
    }

    fn set_pointer(&mut self, shape: Option<PointerShape>) -> ServiceResult {
        let cursor = PointerCursor::Shape(shape.unwrap_or(PointerShape::Default));
        self.state
            .borrow_mut()
            .actions
            .push(WindowAction::SetPointer(cursor));
        Ok(())
    }

    fn set_caret_area(&mut self, area: Option<CellRect>) -> ServiceResult {
        self.state
            .borrow_mut()
            .actions
            .push(WindowAction::SetCaretArea(area));
        Ok(())
    }

    fn notify(&mut self, notification: &HostNotification) -> ServiceResult {
        self.state
            .borrow_mut()
            .actions
            .push(WindowAction::Notify(Notification {
                summary: notification.title.clone(),
                body: notification.body.clone(),
                urgency: NotificationUrgency::Normal,
                timeout: NotificationTimeout::Default,
                replaces: None,
            }));
        Ok(())
    }

    fn open_url(&mut self, url: &str) -> ServiceResult {
        tui_lipan_desktop_window::validate_url(url)
            .map_err(|err| HostServiceError::Failed(err.to_string()))?;
        self.state
            .borrow_mut()
            .actions
            .push(WindowAction::OpenUrl(url.to_owned()));
        Ok(())
    }

    fn ring_bell(&mut self) -> ServiceResult {
        self.state.borrow_mut().actions.push(WindowAction::RingBell);
        Ok(())
    }

    fn color_scheme(&mut self) -> ServiceResult<HostColorScheme> {
        self.state
            .borrow()
            .color_scheme
            .map(to_host_color_scheme)
            .ok_or(HostServiceError::Unsupported)
    }

    fn palette(&mut self) -> ServiceResult<HostTerminalColors> {
        Ok(self.state.borrow().palette)
    }

    fn supports_drag_and_drop(&self) -> bool {
        self.state.borrow().drag_drop_support == DragDropSupport::FilesOnly
    }

    fn drag_and_drop(&mut self, command: &TaggedCommand) -> ServiceResult {
        let mut state = self.state.borrow_mut();
        if state.drag_drop_support != DragDropSupport::FilesOnly {
            return Err(HostServiceError::Unsupported);
        }
        match &command.command {
            ProgramCommand::AcceptDrops { .. }
            | ProgramCommand::StopAcceptingDrops
            | ProgramCommand::DropMachineId(_)
            | ProgramCommand::DropStatus { .. } => Ok(()),
            ProgramCommand::RequestData(target) => {
                match (*target, state.dropped_files.as_deref()) {
                    (DataTarget::Mime { index: 1 }, Some(paths)) => {
                        let uris: Vec<String> =
                            paths.iter().filter_map(|path| file_uri(path)).collect();
                        let bytes = format_uri_list(&uris);
                        if !bytes.is_empty() {
                            state
                                .synthetic_events
                                .push(HostEvent::DragAndDrop(TaggedEvent {
                                    client_id: command.client_id,
                                    event: TerminalEvent::Data {
                                        target: *target,
                                        kind: None,
                                        remote: false,
                                        bytes,
                                        end: false,
                                    },
                                }));
                        }
                        state
                            .synthetic_events
                            .push(HostEvent::DragAndDrop(TaggedEvent {
                                client_id: command.client_id,
                                event: TerminalEvent::Data {
                                    target: *target,
                                    kind: None,
                                    remote: false,
                                    bytes: Vec::new(),
                                    end: true,
                                },
                            }));
                    }
                    _ => {
                        state
                            .synthetic_events
                            .push(HostEvent::DragAndDrop(TaggedEvent {
                                client_id: command.client_id,
                                event: TerminalEvent::DataError {
                                    target: Some(*target),
                                    error: DndError::new(ErrorCode::NotFound),
                                },
                            }));
                    }
                }
                Ok(())
            }
            ProgramCommand::FinishDrop { .. } => {
                state.dropped_files = None;
                Ok(())
            }
            _ => Err(HostServiceError::Unsupported),
        }
    }
}

pub(crate) const fn to_host_color_scheme(scheme: ColorScheme) -> HostColorScheme {
    match scheme {
        ColorScheme::Light => HostColorScheme::Light,
        ColorScheme::Dark => HostColorScheme::Dark,
    }
}

fn caret_rect_to_physical(area: CellRect, cell_pixels: [u32; 2]) -> PhysicalRect {
    let [cell_w, cell_h] = cell_pixels;
    let x = i64::from(area.x.max(0)).saturating_mul(i64::from(cell_w));
    let y = i64::from(area.y.max(0)).saturating_mul(i64::from(cell_h));
    let width = u32::from(area.w.max(1)).saturating_mul(cell_w);
    let height = u32::from(area.h.max(1)).saturating_mul(cell_h);
    PhysicalRect {
        x: i32::try_from(x).unwrap_or(i32::MAX),
        y: i32::try_from(y).unwrap_or(i32::MAX),
        width,
        height,
    }
}

/// Adapts `tui_lipan_desktop_window::ClipboardService` to `tui_lipan`'s synchronous
/// `ClipboardProvider` trait.
///
/// Writes enqueue immediately onto the clipboard owner thread without blocking. Reads use
/// `ClipboardService::read_blocking`, which enforces the service's bounded timeout and detached
/// reader safeguards until `tui-lipan` adds async clipboard reads.
struct DesktopClipboard {
    service: Arc<ClipboardService>,
}

impl DesktopClipboard {
    fn new(service: Arc<ClipboardService>) -> Self {
        Self { service }
    }

    fn read_text(
        &self,
        selection: ClipboardSelection,
        op: ClipboardOperation,
    ) -> Result<String, ClipboardError> {
        match self
            .service
            .read_blocking(selection, ClipboardFormat::Text)
            .map_err(|err| map_clipboard_error(op, err))?
        {
            Some(ClipboardContent::Text(text)) => Ok(text),
            Some(_) | None => Ok(String::new()),
        }
    }
}

impl ClipboardProvider for DesktopClipboard {
    fn read_clipboard_text(&mut self) -> Result<String, ClipboardError> {
        self.read_text(
            ClipboardSelection::Clipboard,
            ClipboardOperation::ReadClipboard,
        )
    }

    fn write_clipboard_text(&mut self, text: &str) -> Result<(), ClipboardError> {
        let _ = self.service.write(
            ClipboardSelection::Clipboard,
            ClipboardContent::Text(text.to_owned()),
        );
        Ok(())
    }

    fn read_clipboard_content(&mut self) -> Result<Option<LipanClipboardContent>, ClipboardError> {
        match self
            .service
            .read_blocking(ClipboardSelection::Clipboard, ClipboardFormat::Files)
        {
            Ok(Some(ClipboardContent::Files(files))) if !files.is_empty() => {
                return Ok(Some(LipanClipboardContent::Files(files)));
            }
            Ok(_) | Err(WindowServiceError::Unsupported { .. }) => {}
            Err(err) => {
                return Err(map_clipboard_error(
                    ClipboardOperation::ReadFileClipboard,
                    err,
                ));
            }
        }
        match self
            .service
            .read_blocking(ClipboardSelection::Clipboard, ClipboardFormat::Image)
        {
            Ok(Some(ClipboardContent::Image(image))) => {
                let encoded = encode_png(&image).map_err(|detail| {
                    ClipboardError::provider(ClipboardOperation::ReadImageClipboard, detail)
                })?;
                return Ok(Some(LipanClipboardContent::Image(
                    ImageContent::from_bytes(&encoded, ImageFormat::Png),
                )));
            }
            Ok(_) | Err(WindowServiceError::Unsupported { .. }) => {}
            Err(err) => {
                return Err(map_clipboard_error(
                    ClipboardOperation::ReadImageClipboard,
                    err,
                ));
            }
        }
        match self
            .service
            .read_blocking(ClipboardSelection::Clipboard, ClipboardFormat::Text)
            .map_err(|err| map_clipboard_error(ClipboardOperation::ReadClipboard, err))?
        {
            Some(ClipboardContent::Text(text)) => Ok(Some(LipanClipboardContent::Text(text))),
            Some(_) | None => Ok(None),
        }
    }

    fn read_primary_selection_text(&mut self) -> Result<String, ClipboardError> {
        self.read_text(
            ClipboardSelection::Primary,
            ClipboardOperation::ReadPrimarySelection,
        )
    }

    fn write_primary_selection_text(&mut self, text: &str) -> Result<(), ClipboardError> {
        if !self.supports_primary_selection() {
            return Err(ClipboardError::unsupported(
                ClipboardOperation::WritePrimarySelection,
            ));
        }
        let _ = self.service.write(
            ClipboardSelection::Primary,
            ClipboardContent::Text(text.to_owned()),
        );
        Ok(())
    }

    fn supports_primary_selection(&self) -> bool {
        cfg!(all(unix, not(target_os = "macos")))
    }

    fn read_clipboard_image(&mut self) -> Result<ImageContent, ClipboardError> {
        match self
            .service
            .read_blocking(ClipboardSelection::Clipboard, ClipboardFormat::Image)
            .map_err(|err| map_clipboard_error(ClipboardOperation::ReadImageClipboard, err))?
        {
            Some(ClipboardContent::Image(image)) => {
                let encoded = encode_png(&image).map_err(|detail| {
                    ClipboardError::provider(ClipboardOperation::ReadImageClipboard, detail)
                })?;
                Ok(ImageContent::from_bytes(&encoded, ImageFormat::Png))
            }
            Some(_) | None => Err(ClipboardError::provider(
                ClipboardOperation::ReadImageClipboard,
                "clipboard does not contain an image",
            )),
        }
    }

    fn write_clipboard_image(&mut self, content: &ImageContent) -> Result<(), ClipboardError> {
        let bytes = content.to_bytes().map_err(|err| {
            ClipboardError::invalid_input(ClipboardOperation::WriteImageClipboard, err.to_string())
        })?;
        let image = decode_png(&bytes).map_err(|detail| {
            ClipboardError::invalid_input(ClipboardOperation::WriteImageClipboard, detail)
        })?;
        let _ = self.service.write(
            ClipboardSelection::Clipboard,
            ClipboardContent::Image(image),
        );
        Ok(())
    }

    fn read_clipboard_files(&mut self) -> Result<Vec<PathBuf>, ClipboardError> {
        match self
            .service
            .read_blocking(ClipboardSelection::Clipboard, ClipboardFormat::Files)
            .map_err(|err| map_clipboard_error(ClipboardOperation::ReadFileClipboard, err))?
        {
            Some(ClipboardContent::Files(files)) => Ok(files),
            Some(_) | None => Ok(Vec::new()),
        }
    }

    fn write_clipboard_files(&mut self, paths: &[PathBuf]) -> Result<(), ClipboardError> {
        let _ = self.service.write(
            ClipboardSelection::Clipboard,
            ClipboardContent::Files(paths.to_vec()),
        );
        Ok(())
    }

    fn supports_file_clipboard(&self) -> bool {
        true
    }
}

fn map_clipboard_error(op: ClipboardOperation, err: WindowServiceError) -> ClipboardError {
    match err {
        WindowServiceError::Unsupported { .. } => ClipboardError::unsupported(op),
        WindowServiceError::InvalidInput { reason, .. } => {
            ClipboardError::invalid_input(op, reason)
        }
        WindowServiceError::Failed { detail, .. } => ClipboardError::provider(op, detail),
        WindowServiceError::TimedOut { .. } => {
            ClipboardError::provider(op, "clipboard read timed out")
        }
    }
}

fn encode_png(image: &ClipboardImage) -> Result<Vec<u8>, String> {
    image.validate().map_err(|err| err.to_string())?;
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, image.width, image.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().map_err(|err| err.to_string())?;
        writer
            .write_image_data(&image.rgba)
            .map_err(|err| err.to_string())?;
    }
    Ok(out)
}

fn decode_png(bytes: &[u8]) -> Result<ClipboardImage, String> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
    let mut reader = decoder.read_info().map_err(|err| err.to_string())?;
    let size = reader
        .output_buffer_size()
        .ok_or_else(|| String::from("PNG image buffer size overflow"))?;
    let mut buf = vec![0u8; size];
    let info = reader.next_frame(&mut buf).map_err(|err| err.to_string())?;
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf[..info.buffer_size()].to_vec(),
        png::ColorType::Rgb => {
            let src = &buf[..info.buffer_size()];
            let mut dst = Vec::with_capacity((src.len() / 3) * 4);
            for chunk in src.chunks_exact(3) {
                dst.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            dst
        }
        other => {
            return Err(format!(
                "unsupported PNG color type for clipboard: {other:?}"
            ));
        }
    };
    let image = ClipboardImage {
        width: info.width,
        height: info.height,
        rgba,
    };
    image.validate().map_err(|err| err.to_string())?;
    Ok(image)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_services_bridge_queues_actions_and_serves_dropped_file_uri_list() {
        let palette = Palette::dark();
        let bridge = ServiceBridge::new(
            None,
            Some(ColorScheme::Dark),
            &palette,
            DragDropSupport::FilesOnly,
        );
        let mut host = bridge.host_services();

        assert_eq!(host.color_scheme(), Ok(HostColorScheme::Dark));
        assert_eq!(host.palette(), Ok(palette.to_host_colors()));
        assert!(host.supports_drag_and_drop());
        assert!(host.open_url("not a url").is_err());
        assert!(host.open_url("https://example.com").is_ok());
        assert!(host.set_title("Editor").is_ok());
        assert!(host.set_pointer(Some(PointerShape::Text)).is_ok());
        assert!(
            host.set_caret_area(Some(CellRect {
                x: 4,
                y: 2,
                w: 1,
                h: 1,
            }))
            .is_ok()
        );
        assert!(host.ring_bell().is_ok());
        assert!(host.notify(&HostNotification::new("Done", "Built")).is_ok());

        bridge.set_dropped_files(vec![
            PathBuf::from("/tmp/a.txt"),
            PathBuf::from("/tmp/b.txt"),
        ]);
        assert!(
            host.drag_and_drop(&TaggedCommand {
                client_id: Some(7),
                command: ProgramCommand::RequestData(DataTarget::Mime { index: 1 }),
            })
            .is_ok()
        );
        let events = bridge.take_synthetic_events();
        assert_eq!(events.len(), 2);
        assert!(matches!(
            &events[0],
            HostEvent::DragAndDrop(TaggedEvent {
                client_id: Some(7),
                event: TerminalEvent::Data {
                    target: DataTarget::Mime { index: 1 },
                    remote: false,
                    bytes,
                    end: false,
                    ..
                },
            }) if String::from_utf8_lossy(bytes).contains("file:///tmp/a.txt")
                && String::from_utf8_lossy(bytes).contains("file:///tmp/b.txt")
        ));
        assert!(matches!(
            &events[1],
            HostEvent::DragAndDrop(TaggedEvent {
                client_id: Some(7),
                event: TerminalEvent::Data {
                    target: DataTarget::Mime { index: 1 },
                    bytes,
                    end: true,
                    ..
                },
            }) if bytes.is_empty()
        ));

        assert!(
            host.drag_and_drop(&TaggedCommand {
                client_id: None,
                command: ProgramCommand::FinishDrop {
                    operation: tui_lipan::dnd::DropOperation::Copy,
                },
            })
            .is_ok()
        );
        assert!(
            host.drag_and_drop(&TaggedCommand {
                client_id: None,
                command: ProgramCommand::RequestData(DataTarget::Mime { index: 1 }),
            })
            .is_ok()
        );
        let after_finish = bridge.take_synthetic_events();
        assert!(matches!(
            &after_finish[0],
            HostEvent::DragAndDrop(TaggedEvent {
                event: TerminalEvent::DataError {
                    target: Some(DataTarget::Mime { index: 1 }),
                    error,
                },
                ..
            }) if error.code == ErrorCode::NotFound
        ));
    }

    #[test]
    fn png_clipboard_roundtrip_preserves_rgba() {
        let original = ClipboardImage {
            width: 2,
            height: 2,
            rgba: vec![
                255, 0, 0, 255, 0, 255, 0, 128, // row 0
                0, 0, 255, 255, 255, 255, 255, 0, // row 1
            ],
        };
        let encoded = encode_png(&original).expect("encode");
        let decoded = decode_png(&encoded).expect("decode");
        assert_eq!(decoded, original);
    }

    #[test]
    fn caret_area_scales_from_cells_to_physical_pixels() {
        assert_eq!(
            caret_rect_to_physical(
                CellRect {
                    x: 3,
                    y: 5,
                    w: 2,
                    h: 1,
                },
                [9, 18],
            ),
            PhysicalRect {
                x: 27,
                y: 90,
                width: 18,
                height: 18,
            }
        );
    }
}
