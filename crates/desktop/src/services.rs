use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;

use tui_lipan::host::{
    ActivationOutcome, ActivationToken, ClipboardFormat as HostClipboardFormat,
    ClipboardSelection as HostClipboardSelection, HostServices, HostWindowId,
    Notification as HostNotification, Reply, ServiceError as HostServiceError, ServiceResult,
    WindowFont, WindowFullscreen, WindowRequest, WindowZoom,
};
use tui_lipan::style::{
    ColorScheme as HostColorScheme, HostTerminalColors, PointerShape, Rect as CellRect,
};
use tui_lipan::{ClipboardContent as LipanClipboardContent, ImageContent, ImageFormat};
use tui_lipan_desktop_window::{
    Attention, ClipboardContent, ClipboardEvent, ClipboardFormat, ClipboardOutcome,
    ClipboardRequestId, ClipboardSelection, ClipboardService, ColorScheme, Notification,
    NotificationEvent, NotificationOutcome, NotificationRequestId, NotificationTimeout,
    NotificationUrgency, PhysicalRect, PointerCursor, ServiceError as WindowServiceError, UrlEvent,
    UrlOpenId, WindowServices,
};

use crate::palette::Palette;

/// Multi-window operations queued by a `HostedApp` and executed by `DesktopApp`.
pub(crate) enum WindowOp {
    Open {
        request: WindowRequest,
        reply: Reply<HostWindowId>,
    },
    Focus(HostWindowId),
    Close(HostWindowId),
    DragAndDrop(tui_lipan::dnd::TaggedCommand),
    /// A text drag image to draw with the window's fonts, then send on as pixels.
    DragLabel {
        client_id: Option<u32>,
        image: u32,
        text: String,
        /// The font size relative to the window's, as a fraction.
        scale: (u32, u32),
        opaque: bool,
    },
}

/// Font changes are applied before the host's next layout and frame.
pub(crate) enum FontRequest {
    Set(WindowFont, Reply<Vec<String>>),
    Zoom(WindowZoom),
}

/// Live window appearance changes applied before the host's next layout and frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum AppearanceRequest {
    BackgroundOpacity(f32),
    WindowPadding([u16; 2]),
    RenderPalette(Option<HostTerminalColors>),
}

/// Actions requested by `HostedApp` through `HostServices` and flushed to `WindowServices`.
enum WindowAction {
    SetTitle(String),
    DragAndDrop(tui_lipan::dnd::TaggedCommand),
    Activate(Option<ActivationToken>, Reply<ActivationOutcome>),
    SetPointer(PointerCursor),
    SetCaretArea(Option<CellRect>),
    SetFullscreen(WindowFullscreen),
    Notify {
        notification: Notification,
        reply: Reply,
        /// Answered when the user clicks the notification, for an app that asked.
        clicked: Option<Reply>,
    },
    /// Bring the window forward for a click on a notification it posted.
    Raise(Option<ActivationToken>),
    OpenUrl {
        url: String,
        reply: Reply,
    },
    RingBell,
    WindowOp(WindowOp),
}

struct BridgeState {
    window: Option<HostWindowId>,
    drag_and_drop: bool,
    /// A text drag image still arriving.
    drag_label: Vec<u8>,
    clipboard: Option<Arc<ClipboardService>>,
    live_windows: Rc<RefCell<HashSet<HostWindowId>>>,
    color_scheme: Option<ColorScheme>,
    palette: HostTerminalColors,
    actions: Vec<WindowAction>,
    fonts: Vec<FontRequest>,
    appearance: Vec<AppearanceRequest>,
    pending_clipboard_reads: HashMap<ClipboardRequestId, Reply<Option<LipanClipboardContent>>>,
    pending_clipboard_writes: HashMap<ClipboardRequestId, Reply>,
    pending_urls: HashMap<UrlOpenId, Reply>,
    pending_notifications: HashMap<NotificationRequestId, Reply>,
    /// The notifications this window posted that can still be clicked, oldest first.
    posted_notifications: VecDeque<(NotificationRequestId, Option<Reply>)>,
}

/// Event-loop-thread bridge between `tui_lipan::host::HostServices` (owned by `HostedApp`) and
/// `tui_lipan_desktop_window::WindowServices` (borrowed during `WindowApp` callbacks).
#[derive(Clone)]
pub(crate) struct ServiceBridge {
    state: Rc<RefCell<BridgeState>>,
}

impl ServiceBridge {
    pub(crate) fn new(
        window: Option<HostWindowId>,
        clipboard: Option<Arc<ClipboardService>>,
        live_windows: Rc<RefCell<HashSet<HostWindowId>>>,
        color_scheme: Option<ColorScheme>,
        palette: &Palette,
    ) -> Self {
        Self {
            state: Rc::new(RefCell::new(BridgeState {
                window,
                drag_and_drop: false,
                drag_label: Vec::new(),
                clipboard,
                live_windows,
                color_scheme,
                palette: palette.to_host_colors(),
                actions: Vec::new(),
                fonts: Vec::new(),
                appearance: Vec::new(),
                pending_clipboard_reads: HashMap::new(),
                pending_clipboard_writes: HashMap::new(),
                pending_urls: HashMap::new(),
                pending_notifications: HashMap::new(),
                posted_notifications: VecDeque::new(),
            })),
        }
    }

    /// Whether the window takes part in drag and drop; set before the app starts.
    pub(crate) fn set_drag_and_drop(&self, supported: bool) {
        self.state.borrow_mut().drag_and_drop = supported;
    }

    pub(crate) fn host_services(&self) -> DesktopHostServices {
        DesktopHostServices {
            state: Rc::clone(&self.state),
        }
    }

    pub(crate) fn take_font_requests(&self) -> Vec<FontRequest> {
        std::mem::take(&mut self.state.borrow_mut().fonts)
    }

    pub(crate) fn take_appearance_requests(&self) -> Vec<AppearanceRequest> {
        std::mem::take(&mut self.state.borrow_mut().appearance)
    }

    pub(crate) fn set_color_scheme(&self, scheme: Option<ColorScheme>) {
        self.state.borrow_mut().color_scheme = scheme;
    }

    pub(crate) fn set_palette(&self, palette: &Palette) {
        self.state.borrow_mut().palette = palette.to_host_colors();
    }

    /// The window op for a drag-and-drop command; a text image is collected until it is whole.
    fn drag_op(&self, command: tui_lipan::dnd::TaggedCommand) -> Option<WindowOp> {
        use tui_lipan::dnd::{DragImageFormat, ProgramCommand};
        let ProgramCommand::PresentImage {
            image,
            format: DragImageFormat::Text,
            width,
            height,
            opacity,
            bytes,
            end,
        } = command.command
        else {
            return Some(WindowOp::DragAndDrop(command));
        };
        let mut state = self.state.borrow_mut();
        state.drag_label.extend_from_slice(&bytes);
        if !end {
            return None;
        }
        let text = String::from_utf8_lossy(&std::mem::take(&mut state.drag_label)).into_owned();
        Some(WindowOp::DragLabel {
            client_id: command.client_id,
            image,
            text,
            scale: (width, height),
            opaque: opacity >= 512,
        })
    }

    /// Applies queued host service actions onto the active native window, returning any
    /// multi-window lifecycle operations for `DesktopApp` to execute.
    pub(crate) fn flush(
        &self,
        window: &mut WindowServices<'_>,
        cell_pixels: [u32; 2],
    ) -> Vec<WindowOp> {
        let actions = std::mem::take(&mut self.state.borrow_mut().actions);
        let mut window_ops = Vec::new();
        for action in actions {
            match action {
                WindowAction::SetTitle(title) => window.set_title(&title),
                WindowAction::DragAndDrop(command) => {
                    window_ops.extend(self.drag_op(command));
                }
                WindowAction::Activate(token, reply) => window.activate(token, reply),
                WindowAction::SetPointer(cursor) => window.set_pointer(cursor),
                WindowAction::SetCaretArea(Some(area)) => {
                    window.set_ime_allowed(true);
                    window.set_ime_caret(caret_rect_to_physical(area, cell_pixels));
                }
                WindowAction::SetCaretArea(None) => {
                    window.set_ime_allowed(false);
                }
                WindowAction::SetFullscreen(fullscreen) => {
                    window.set_fullscreen(fullscreen);
                }
                WindowAction::Notify {
                    notification,
                    reply,
                    clicked,
                } => {
                    let id = window.notifications().send(notification);
                    self.track_notification(id, reply, clicked);
                }
                WindowAction::Raise(token) => window.raise(token),
                WindowAction::OpenUrl { url, reply } => match window.urls().open(&url) {
                    Ok(id) => {
                        self.state.borrow_mut().pending_urls.insert(id, reply);
                    }
                    Err(err) => {
                        reply.answer(Err(map_service_error(err)));
                    }
                },
                WindowAction::RingBell => {
                    window.request_attention(Some(Attention::Informational));
                }
                WindowAction::WindowOp(op) => window_ops.push(op),
            }
        }
        window_ops
    }

    pub(crate) fn handle_clipboard_event(&self, event: &ClipboardEvent) {
        match &event.outcome {
            ClipboardOutcome::Read(result) => {
                let reply = self
                    .state
                    .borrow_mut()
                    .pending_clipboard_reads
                    .remove(&event.id);
                if let Some(reply) = reply {
                    reply.answer(convert_clipboard_read(result));
                }
            }
            ClipboardOutcome::Write(result) => {
                let reply = self
                    .state
                    .borrow_mut()
                    .pending_clipboard_writes
                    .remove(&event.id);
                if let Some(reply) = reply {
                    reply.answer(result.clone().map_err(map_service_error));
                }
            }
        }
    }

    pub(crate) fn handle_url_event(&self, event: &UrlEvent) {
        let reply = self.state.borrow_mut().pending_urls.remove(&event.id);
        if let Some(reply) = reply {
            reply.answer(event.outcome.clone().map_err(map_service_error));
        }
    }

    /// Answer what this window asked about a notification. Events for every window's
    /// notifications come to each window.
    pub(crate) fn handle_notification_event(&self, event: &NotificationEvent) {
        match &event.outcome {
            NotificationOutcome::Sent(result) => {
                let reply = self
                    .state
                    .borrow_mut()
                    .pending_notifications
                    .remove(&event.id);
                if let Some(reply) = reply {
                    reply.answer(
                        result
                            .as_ref()
                            .map(|_| ())
                            .map_err(|err| map_service_error(err.clone())),
                    );
                }
                if result.is_err() {
                    self.forget_notification(event.id);
                }
            }
            NotificationOutcome::Clicked(token) => {
                let Some((_, clicked)) = self.forget_notification(event.id) else {
                    return;
                };
                self.state
                    .borrow_mut()
                    .actions
                    .push(WindowAction::Raise(token.clone()));
                if let Some(clicked) = clicked {
                    clicked.answer(Ok(()));
                }
            }
            NotificationOutcome::Dismissed => {
                self.forget_notification(event.id);
            }
            _ => {}
        }
    }

    /// Wait for what comes of the notification `id` this window sent.
    fn track_notification(&self, id: NotificationRequestId, reply: Reply, clicked: Option<Reply>) {
        let mut state = self.state.borrow_mut();
        state.pending_notifications.insert(id, reply);
        state.posted_notifications.push_back((id, clicked));
    }

    /// Stop following a notification this window posted. `None` if it was not this window's.
    fn forget_notification(
        &self,
        id: NotificationRequestId,
    ) -> Option<(NotificationRequestId, Option<Reply>)> {
        let mut state = self.state.borrow_mut();
        let index = state
            .posted_notifications
            .iter()
            .position(|(posted, _)| *posted == id)?;
        state.posted_notifications.remove(index)
    }

    #[cfg(test)]
    pub(crate) fn drain_window_ops_for_test(&self) -> Vec<WindowOp> {
        let actions = std::mem::take(&mut self.state.borrow_mut().actions);
        actions
            .into_iter()
            .filter_map(|action| match action {
                WindowAction::WindowOp(op) => Some(op),
                _ => None,
            })
            .collect()
    }
}

/// `tui_lipan::host::HostServices` implementation backed by [`ServiceBridge`].
pub(crate) struct DesktopHostServices {
    state: Rc<RefCell<BridgeState>>,
}

impl DesktopHostServices {
    fn push_notification(
        &self,
        notification: &HostNotification,
        reply: Reply,
        clicked: Option<Reply>,
    ) {
        self.state.borrow_mut().actions.push(WindowAction::Notify {
            notification: Notification {
                summary: notification.title.clone(),
                body: notification.body.clone(),
                urgency: NotificationUrgency::Normal,
                timeout: NotificationTimeout::Default,
                replaces: None,
            },
            reply,
            clicked,
        });
    }
}

impl HostServices for DesktopHostServices {
    fn supports_window_font(&self) -> bool {
        true
    }

    fn set_window_font(&mut self, font: WindowFont, reply: Reply<Vec<String>>) {
        self.state
            .borrow_mut()
            .fonts
            .push(FontRequest::Set(font, reply));
    }

    fn zoom_window(&mut self, zoom: WindowZoom) -> ServiceResult {
        self.state.borrow_mut().fonts.push(FontRequest::Zoom(zoom));
        Ok(())
    }

    fn set_background_opacity(&mut self, opacity: f32) -> ServiceResult {
        self.state
            .borrow_mut()
            .appearance
            .push(AppearanceRequest::BackgroundOpacity(opacity));
        Ok(())
    }

    fn set_window_padding(&mut self, horizontal: u16, vertical: u16) -> ServiceResult {
        self.state
            .borrow_mut()
            .appearance
            .push(AppearanceRequest::WindowPadding([horizontal, vertical]));
        Ok(())
    }

    fn set_fullscreen(&mut self, fullscreen: WindowFullscreen) -> ServiceResult {
        self.state
            .borrow_mut()
            .actions
            .push(WindowAction::SetFullscreen(fullscreen));
        Ok(())
    }

    fn has_primary_selection(&self) -> bool {
        cfg!(all(unix, not(target_os = "macos")))
    }

    fn read_clipboard(
        &mut self,
        selection: HostClipboardSelection,
        format: HostClipboardFormat,
        reply: Reply<Option<LipanClipboardContent>>,
    ) {
        let mut state = self.state.borrow_mut();
        let Some(clipboard) = state.clipboard.clone() else {
            reply.answer(Err(HostServiceError::Unsupported));
            return;
        };
        let id = clipboard.read(map_selection(selection), map_format(format));
        state.pending_clipboard_reads.insert(id, reply);
    }

    fn write_clipboard(
        &mut self,
        selection: HostClipboardSelection,
        content: LipanClipboardContent,
        reply: Reply,
    ) {
        let window_content = match convert_clipboard_write(content) {
            Ok(content) => content,
            Err(err) => {
                reply.answer(Err(HostServiceError::Failed(err)));
                return;
            }
        };
        let mut state = self.state.borrow_mut();
        let Some(clipboard) = state.clipboard.clone() else {
            reply.answer(Err(HostServiceError::Unsupported));
            return;
        };
        let id = clipboard.write(map_selection(selection), window_content);
        state.pending_clipboard_writes.insert(id, reply);
    }

    fn activate(&mut self, token: Option<ActivationToken>, reply: Reply<ActivationOutcome>) {
        self.state
            .borrow_mut()
            .actions
            .push(WindowAction::Activate(token, reply));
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

    fn notify(&mut self, notification: &HostNotification, reply: Reply) {
        self.push_notification(notification, reply, None);
    }

    fn notify_clickable(&mut self, notification: &HostNotification, reply: Reply, clicked: Reply) {
        self.push_notification(notification, reply, Some(clicked));
    }

    fn open_url(&mut self, url: &str, reply: Reply) {
        if let Err(err) = tui_lipan_desktop_window::validate_url(url) {
            reply.answer(Err(HostServiceError::Failed(err.to_string())));
            return;
        }
        self.state.borrow_mut().actions.push(WindowAction::OpenUrl {
            url: url.to_owned(),
            reply,
        });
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

    fn set_render_palette(&mut self, palette: Option<HostTerminalColors>) -> ServiceResult {
        self.state
            .borrow_mut()
            .appearance
            .push(AppearanceRequest::RenderPalette(palette));
        Ok(())
    }

    fn supports_windows(&self) -> bool {
        true
    }

    fn window_id(&self) -> Option<HostWindowId> {
        self.state.borrow().window
    }

    fn supports_drag_and_drop(&self) -> bool {
        self.state.borrow().drag_and_drop
    }

    fn drag_and_drop(&mut self, command: &tui_lipan::dnd::TaggedCommand) -> ServiceResult {
        let mut state = self.state.borrow_mut();
        if !state.drag_and_drop {
            return Err(HostServiceError::Unsupported);
        }
        state
            .actions
            .push(WindowAction::DragAndDrop(command.clone()));
        Ok(())
    }

    fn open_window(&mut self, request: WindowRequest, reply: Reply<HostWindowId>) {
        self.state
            .borrow_mut()
            .actions
            .push(WindowAction::WindowOp(WindowOp::Open { request, reply }));
    }

    fn focus_window(&mut self, id: HostWindowId) -> ServiceResult {
        let mut state = self.state.borrow_mut();
        if !state.live_windows.borrow().contains(&id) {
            return Err(HostServiceError::Failed(format!(
                "window {} is not open",
                id.0
            )));
        }
        state
            .actions
            .push(WindowAction::WindowOp(WindowOp::Focus(id)));
        Ok(())
    }

    fn close_window(&mut self, id: HostWindowId) -> ServiceResult {
        let mut state = self.state.borrow_mut();
        if !state.live_windows.borrow().contains(&id) {
            return Err(HostServiceError::Failed(format!(
                "window {} is not open",
                id.0
            )));
        }
        state
            .actions
            .push(WindowAction::WindowOp(WindowOp::Close(id)));
        Ok(())
    }
}

pub(crate) const fn to_host_color_scheme(scheme: ColorScheme) -> HostColorScheme {
    match scheme {
        ColorScheme::Light => HostColorScheme::Light,
        ColorScheme::Dark => HostColorScheme::Dark,
    }
}

const fn map_selection(selection: HostClipboardSelection) -> ClipboardSelection {
    match selection {
        HostClipboardSelection::Clipboard => ClipboardSelection::Clipboard,
        HostClipboardSelection::Primary => ClipboardSelection::Primary,
    }
}

const fn map_format(format: HostClipboardFormat) -> ClipboardFormat {
    match format {
        HostClipboardFormat::Text => ClipboardFormat::Text,
        HostClipboardFormat::Image => ClipboardFormat::Png,
        HostClipboardFormat::Files => ClipboardFormat::Files,
    }
}

fn map_service_error(err: WindowServiceError) -> HostServiceError {
    match err {
        WindowServiceError::Unsupported { .. } => HostServiceError::Unsupported,
        WindowServiceError::InvalidInput { reason, .. } => HostServiceError::Failed(reason),
        WindowServiceError::Failed { detail, .. } => HostServiceError::Failed(detail),
        WindowServiceError::TimedOut { service } => {
            HostServiceError::Failed(format!("{service} timed out"))
        }
    }
}

fn convert_clipboard_read(
    result: &Result<Option<ClipboardContent>, WindowServiceError>,
) -> ServiceResult<Option<LipanClipboardContent>> {
    match result {
        Ok(None) => Ok(None),
        Ok(Some(ClipboardContent::Text(text))) => {
            Ok(Some(LipanClipboardContent::Text(text.clone())))
        }
        Ok(Some(ClipboardContent::Files(files))) => {
            Ok(Some(LipanClipboardContent::Files(files.clone())))
        }
        Ok(Some(ClipboardContent::Png(bytes))) => Ok(Some(LipanClipboardContent::Image(
            ImageContent::from_bytes(bytes, ImageFormat::Png),
        ))),
        Ok(Some(ClipboardContent::Image(_))) => Err(HostServiceError::Failed(String::from(
            "unexpected unencoded RGBA image from PNG clipboard read",
        ))),
        Err(err) => Err(map_service_error(err.clone())),
    }
}

fn convert_clipboard_write(content: LipanClipboardContent) -> Result<ClipboardContent, String> {
    match content {
        LipanClipboardContent::Text(text) => Ok(ClipboardContent::Text(text)),
        LipanClipboardContent::Files(files) => Ok(ClipboardContent::Files(files)),
        LipanClipboardContent::Image(image) => {
            let bytes = image.to_bytes().map_err(|err| err.to_string())?;
            Ok(ClipboardContent::Png(bytes))
        }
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

#[cfg(test)]
mod tests {
    use tui_lipan::host::{HostProfile, HostedApp, PixelSize as HostPixelSize};
    use tui_lipan::prelude::*;

    use super::*;

    struct ServiceProbe;

    #[derive(Clone, Debug)]
    enum ProbeMsg {
        Read(ServiceResult<Option<LipanClipboardContent>>),
        Url(ServiceResult),
        Notify(ServiceResult),
    }

    #[derive(Default)]
    struct ProbeState {
        read: Option<ServiceResult<Option<LipanClipboardContent>>>,
        url: Option<ServiceResult>,
        notify: Option<ServiceResult>,
    }

    impl Component for ServiceProbe {
        type Message = ProbeMsg;
        type Properties = ();
        type State = ProbeState;

        fn create_state(&self, _props: &()) -> ProbeState {
            ProbeState::default()
        }

        fn init(&mut self, ctx: &mut Context<Self>) -> Update {
            let _ = ctx.host().read_clipboard(
                HostClipboardSelection::Clipboard,
                HostClipboardFormat::Text,
                ctx.link().callback(ProbeMsg::Read),
            );
            let _ = ctx.host().copy("hello");
            let _ = ctx
                .host()
                .on_done(ctx.link().callback(ProbeMsg::Url))
                .open_url("https://example.com");
            let _ = ctx
                .host()
                .on_done(ctx.link().callback(ProbeMsg::Notify))
                .notify(&HostNotification::new("Done", "Built"));
            Update::none()
        }

        fn update(&mut self, msg: ProbeMsg, ctx: &mut Context<Self>) -> Update {
            match msg {
                ProbeMsg::Read(res) => ctx.state.read = Some(res),
                ProbeMsg::Url(res) => ctx.state.url = Some(res),
                ProbeMsg::Notify(res) => ctx.state.notify = Some(res),
            }
            Update::render()
        }

        fn view(&self, ctx: &Context<Self>) -> Element {
            Text::new(format!(
                "r={} u={} n={}",
                ctx.state.read.is_some(),
                ctx.state.url.is_some(),
                ctx.state.notify.is_some(),
            ))
            .into()
        }
    }

    #[test]
    fn host_services_bridge_reports_palette_scheme_and_immediate_actions() {
        let palette = Palette::dark();
        let live = Rc::new(RefCell::new(HashSet::from([HostWindowId(1)])));
        let bridge = ServiceBridge::new(
            Some(HostWindowId(1)),
            None,
            live,
            Some(ColorScheme::Dark),
            &palette,
        );
        let mut host = bridge.host_services();

        assert_eq!(host.window_id(), Some(HostWindowId(1)));
        assert_eq!(host.color_scheme(), Ok(HostColorScheme::Dark));
        assert_eq!(host.palette(), Ok(palette.to_host_colors()));
        assert!(!host.supports_drag_and_drop());
        assert!(host.supports_windows());
        assert!(host.focus_window(HostWindowId(1)).is_ok());
        assert!(host.focus_window(HostWindowId(99)).is_err());
        assert!(host.close_window(HostWindowId(1)).is_ok());
        assert!(host.close_window(HostWindowId(99)).is_err());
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
    }

    #[test]
    fn async_replies_round_trip_through_service_bridge_events() {
        let palette = Palette::dark();
        let live = Rc::new(RefCell::new(HashSet::from([HostWindowId(1)])));
        let bridge = ServiceBridge::new(
            Some(HostWindowId(1)),
            None,
            live,
            Some(ColorScheme::Dark),
            &palette,
        );
        let profile = HostProfile::new(
            40,
            4,
            HostPixelSize {
                width: 8,
                height: 16,
            },
        );
        let mut hosted = HostedApp::new(
            App::new(),
            ServiceProbe,
            (),
            profile,
            bridge.host_services(),
        )
        .expect("hosted app");

        // Advance once so init() issues clipboard, url, and notification requests.
        let _ = hosted.advance().expect("advance");
        // Without a ClipboardService attached, clipboard read/write answer Unsupported immediately;
        // URL and notification actions are queued in the bridge awaiting flush.
        let queued_actions = bridge.state.borrow().actions.len();
        assert_eq!(queued_actions, 2);

        // Answer both queued async replies and verify the component receives all four outcomes.
        let actions = std::mem::take(&mut bridge.state.borrow_mut().actions);
        let mut answered_url = false;
        let mut answered_notif = false;
        for action in actions {
            match action {
                WindowAction::OpenUrl { url, reply } => {
                    assert_eq!(url, "https://example.com");
                    reply.answer(Ok(()));
                    answered_url = true;
                }
                WindowAction::Notify {
                    notification,
                    reply,
                    ..
                } => {
                    assert_eq!(notification.summary, "Done");
                    assert_eq!(notification.body, "Built");
                    reply.answer(Ok(()));
                    answered_notif = true;
                }
                _ => {}
            }
        }
        assert!(answered_url && answered_notif);

        let _ = hosted.advance().expect("advance after replies");
        let frame = hosted.frame().expect("frame").expect("rendered frame");
        let row0: String = frame.surfaces[0]
            .cells
            .row(0)
            .filter(|cell| !cell.is_continuation())
            .map(|cell| cell.symbol())
            .collect();
        assert!(
            row0.contains("r=true u=true n=true"),
            "expected all async replies delivered, got: {row0:?}"
        );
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

    /// Sends a clickable notification and counts the clicks it hears of.
    struct ClickProbe;

    impl Component for ClickProbe {
        type Message = ();
        type Properties = ();
        type State = u32;

        fn create_state(&self, _props: &()) -> u32 {
            0
        }

        fn init(&mut self, ctx: &mut Context<Self>) -> Update {
            let clicked = ctx.link().callback(|()| ());
            let _ = ctx
                .host()
                .notify_clickable(&HostNotification::new("Agent", "Waiting"), clicked);
            Update::none()
        }

        fn update(&mut self, (): (), ctx: &mut Context<Self>) -> Update {
            ctx.state += 1;
            Update::render()
        }

        fn view(&self, ctx: &Context<Self>) -> Element {
            Text::new(format!("clicks={}", ctx.state)).into()
        }
    }

    #[test]
    fn a_click_raises_the_window_that_posted_the_notification_and_tells_its_app() {
        let bridge = ServiceBridge::new(
            Some(HostWindowId(1)),
            None,
            Rc::new(RefCell::new(HashSet::from([HostWindowId(1)]))),
            None,
            &Palette::dark(),
        );
        let profile = HostProfile::new(
            20,
            1,
            HostPixelSize {
                width: 8,
                height: 16,
            },
        );
        let mut hosted =
            HostedApp::new(App::new(), ClickProbe, (), profile, bridge.host_services())
                .expect("hosted app");
        let _ = hosted.advance().expect("advance");
        let actions = std::mem::take(&mut bridge.state.borrow_mut().actions);
        let sent = NotificationRequestId(7);
        for action in actions {
            if let WindowAction::Notify { reply, clicked, .. } = action {
                bridge.track_notification(sent, reply, clicked);
            }
        }
        let shown = |hosted: &mut HostedApp<ClickProbe>| {
            let _ = hosted.advance().expect("advance");
            let frame = hosted.frame().expect("frame").expect("rendered frame");
            frame.surfaces[0]
                .cells
                .row(0)
                .filter(|cell| !cell.is_continuation())
                .map(|cell| cell.symbol())
                .collect::<String>()
        };
        let click = |id| NotificationEvent {
            id,
            outcome: NotificationOutcome::Clicked(Some(ActivationToken::new("t".into()))),
        };

        // Another window's notification is not this window's to raise.
        bridge.handle_notification_event(&click(NotificationRequestId(8)));
        assert!(bridge.state.borrow().actions.is_empty());

        bridge.handle_notification_event(&click(sent));
        assert!(matches!(
            bridge.state.borrow().actions.as_slice(),
            [WindowAction::Raise(Some(token))] if token.as_str() == "t"
        ));
        assert!(shown(&mut hosted).starts_with("clicks=1"));

        bridge.state.borrow_mut().actions.clear();
        bridge.handle_notification_event(&click(sent));
        assert!(
            bridge.state.borrow().actions.is_empty(),
            "one click per notification"
        );
        assert!(shown(&mut hosted).starts_with("clicks=1"));
    }

    #[test]
    fn host_services_queues_live_window_controls() {
        let bridge = ServiceBridge::new(
            None,
            None,
            Rc::new(RefCell::new(HashSet::new())),
            None,
            &Palette::dark(),
        );
        let mut services = bridge.host_services();
        services.set_background_opacity(0.75).unwrap();
        services.set_window_padding(12, 8).unwrap();
        let override_colors = Palette::light().to_host_colors();
        services.set_render_palette(Some(override_colors)).unwrap();
        services.set_fullscreen(WindowFullscreen::Toggle).unwrap();

        // Observed host palette stays untouched when the app sets its effective render palette.
        assert_eq!(services.palette(), Ok(Palette::dark().to_host_colors()));
        assert_eq!(
            bridge.take_appearance_requests(),
            vec![
                AppearanceRequest::BackgroundOpacity(0.75),
                AppearanceRequest::WindowPadding([12, 8]),
                AppearanceRequest::RenderPalette(Some(override_colors)),
            ]
        );
        assert!(matches!(
            bridge.state.borrow().actions.as_slice(),
            [WindowAction::SetFullscreen(WindowFullscreen::Toggle)]
        ));
    }
}
