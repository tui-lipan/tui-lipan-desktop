//! macOS drag and drop through `AppKit`: a dragging destination over each window's view, and
//! `beginDraggingSession` for drags out.
//!
//! Winit registers the window for file drops; a view registered for the same types takes them
//! first. Ours covers winit's view and lets every mouse event through, so it only sees drags.
//!
//! `AppKit` wants each answer at once, as OLE does: the view answers with what the app said last,
//! and `draggingUpdated` brings a newer answer while the pointer moves or rests. Each offered type
//! is read at the drop. A drag out runs inside the normal event loop.
//!
//! `AppKit` delivers only the types a view registered. Besides files and text, a window registers
//! the types its app lists in `AcceptDrops`. Other MIME types travel as types named
//! `dev.tui-lipan.mime.` followed by the MIME type, with every byte but letters and digits
//! written as `-` and two hex digits.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::Sender;

use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSAutoresizingMaskOptions, NSDragOperation, NSDraggingContext,
    NSDraggingDestination, NSDraggingInfo, NSDraggingItem, NSDraggingSession, NSDraggingSource,
    NSEvent, NSEventModifierFlags, NSEventType, NSImage, NSPasteboard, NSPasteboardItem,
    NSPasteboardType, NSPasteboardTypeFileURL, NSPasteboardTypeString, NSView, NSWindow,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSCopying, NSData, NSObject, NSPoint, NSRect, NSSize, NSString,
    NSURL,
};
use tui_lipan::dnd::{
    DndError, DropOperation, DropOperations, ErrorCode, URI_LIST, file_uri, file_uri_path,
    parse_uri_list,
};
use tui_lipan::host::HostWindowId;
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::Window;

use super::Report;
use super::core::{Backend, Chunk, OfferId};
use super::drag::{Image, Source, SourceReport};
use crate::host::Waker;
use crate::input::Pointer;

/// The most a single dropped type keeps.
const MAX_READ: usize = 64 * 1024 * 1024;
const PLAIN_TEXT: [&str; 2] = ["text/plain;charset=utf-8", "text/plain"];
const MIME_TYPE_PREFIX: &str = "dev.tui-lipan.mime.";

/// A drag over one of our windows: its types as pasteboard types, and what the app answered.
struct Offer {
    pasteboard: Retained<NSPasteboard>,
    formats: Vec<(Arc<str>, Format)>,
    /// What the app said it would do.
    operation: DropOperation,
    /// Each type read at the drop.
    read: Option<Vec<Result<Vec<u8>, ErrorCode>>>,
}

/// Where a MIME type is on the pasteboard.
#[derive(Clone, Copy, PartialEq)]
enum Format {
    /// One file URL per pasteboard item.
    Files,
    /// The string type.
    Text,
    /// A type of its own, named after the MIME type.
    Named,
}

/// What the `AppKit` callbacks and the loop share, on the main thread.
struct Shared {
    waker: Waker,
    reports: Vec<Report>,
    offers: HashMap<OfferId, Offer>,
    /// The drag over one of our windows, where it last was, and what the source allows.
    current: Option<(OfferId, Pointer, DropOperations)>,
    next_offer: OfferId,
    /// The operations the drag out allows, while it lasts.
    dragging: Option<NSDragOperation>,
}

impl Shared {
    fn report(&mut self, report: Report) {
        self.reports.push(report);
        self.waker.wake();
    }
}

struct DropIvars {
    window: HostWindowId,
    shared: Rc<RefCell<Shared>>,
}

define_class!(
    /// A view over a window's content that takes drags and lets every mouse event through.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = DropIvars]
    struct DropView;

    impl DropView {
        #[unsafe(method(hitTest:))]
        fn hit_test(&self, _point: NSPoint) -> *mut NSView {
            std::ptr::null_mut()
        }

        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }
    }

    unsafe impl NSObjectProtocol for DropView {}

    unsafe impl NSDraggingDestination for DropView {
        #[unsafe(method(draggingEntered:))]
        fn dragging_entered(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            self.entered(sender);
            self.answer(sender)
        }

        #[unsafe(method(draggingUpdated:))]
        fn dragging_updated(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            self.moved(sender);
            self.answer(sender)
        }

        #[unsafe(method(draggingExited:))]
        fn dragging_exited(&self, _sender: Option<&ProtocolObject<dyn NSDraggingInfo>>) {
            let mut shared = self.ivars().shared.borrow_mut();
            if shared.current.take().is_some() {
                shared.report(Report::Leave);
            }
        }

        #[unsafe(method(prepareForDragOperation:))]
        fn prepare_for_drag_operation(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> bool {
            self.answer(sender) != NSDragOperation::None
        }

        #[unsafe(method(performDragOperation:))]
        fn perform_drag_operation(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> bool {
            self.dropped(sender)
        }
    }
);

impl DropView {
    fn new(
        main: MainThreadMarker,
        frame: NSRect,
        window: HostWindowId,
        shared: Rc<RefCell<Shared>>,
    ) -> Retained<Self> {
        let view = Self::alloc(main).set_ivars(DropIvars { window, shared });
        // SAFETY: NSView's designated initializer, on the allocated subclass.
        unsafe { msg_send![super(view), initWithFrame: frame] }
    }

    /// Where the drag is, in physical pixels from the window content's top-left corner.
    fn position(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> Pointer {
        let point = self.convertPoint_fromView(sender.draggingLocation(), None);
        let scale = self
            .window()
            .map_or(1.0, |window| window.backingScaleFactor());
        Pointer {
            x: point.x * scale,
            y: point.y * scale,
        }
    }

    fn entered(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) {
        let pasteboard = sender.draggingPasteboard();
        let formats = formats(&pasteboard);
        let position = self.position(sender);
        let operations = operations(incoming(sender.draggingSourceOperationMask()));
        let mut shared = self.ivars().shared.borrow_mut();
        let offer = shared.next_offer;
        shared.next_offer += 1;
        let mimes = formats.iter().map(|(mime, _)| Arc::clone(mime)).collect();
        shared.offers.insert(
            offer,
            Offer {
                pasteboard,
                formats,
                operation: DropOperation::None,
                read: None,
            },
        );
        shared.current = Some((offer, position, operations));
        shared.report(Report::Enter {
            window: self.ivars().window,
            offer,
            position,
            operations,
            mimes,
        });
    }

    fn moved(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) {
        let position = self.position(sender);
        let operations = operations(incoming(sender.draggingSourceOperationMask()));
        let mut shared = self.ivars().shared.borrow_mut();
        if let Some((_, last, last_operations)) = shared.current.as_mut()
            && (*last != position || *last_operations != operations)
        {
            *last = position;
            *last_operations = operations;
            shared.report(Report::Motion {
                position,
                operations,
            });
        }
    }

    /// The app's answer for the drag over us, within what the source allows.
    fn answer(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
        let shared = self.ivars().shared.borrow();
        let answer = shared
            .current
            .and_then(|(offer, ..)| shared.offers.get(&offer))
            .map_or(DropOperation::None, |offer| offer.operation);
        native(answer, incoming(sender.draggingSourceOperationMask()))
    }

    fn dropped(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> bool {
        let accepted = self.answer(sender) != NSDragOperation::None;
        let position = self.position(sender);
        let mut shared = self.ivars().shared.borrow_mut();
        let Some((offer, last, operations)) = shared.current.take() else {
            return false;
        };
        if !accepted {
            // The source hears that the drop was refused; so does the app.
            shared.report(Report::Leave);
            return false;
        }
        if let Some(found) = shared.offers.get_mut(&offer) {
            found.read = Some(
                found
                    .formats
                    .iter()
                    .map(|(mime, format)| read(&found.pasteboard, mime, *format))
                    .collect(),
            );
        }
        if last != position {
            shared.report(Report::Motion {
                position,
                operations,
            });
        }
        shared.report(Report::Drop);
        true
    }
}

struct SourceIvars {
    shared: Rc<RefCell<Shared>>,
}

define_class!(
    /// The source of a drag out of one of our windows.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = SourceIvars]
    struct DragSource;

    unsafe impl NSObjectProtocol for DragSource {}

    unsafe impl NSDraggingSource for DragSource {
        /// Option, Command and Control would narrow the drag to a copy or a link, which a move
        /// such as a pane's then cannot be: the app says what the drag allows. Option is also the
        /// key apps like rozi hold to drag in the first place.
        #[unsafe(method(ignoreModifierKeysForDraggingSession:))]
        fn ignore_modifier_keys(&self, _session: &NSDraggingSession) -> bool {
            true
        }

        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn operation_mask(
            &self,
            _session: &NSDraggingSession,
            _context: NSDraggingContext,
        ) -> NSDragOperation {
            self.ivars()
                .shared
                .borrow()
                .dragging
                .unwrap_or(NSDragOperation::None)
        }

        #[unsafe(method(draggingSession:endedAtPoint:operation:))]
        fn ended(&self, _session: &NSDraggingSession, _point: NSPoint, operation: NSDragOperation) {
            let mut shared = self.ivars().shared.borrow_mut();
            if shared.dragging.take().is_none() {
                return;
            }
            if operation == NSDragOperation::None {
                // The session ends on the key that canceled it, or on the button's release.
                let escaped = MainThreadMarker::new()
                    .and_then(|main| NSApplication::sharedApplication(main).currentEvent())
                    .is_some_and(|event| event.r#type() == NSEventType::KeyDown);
                shared.report(Report::Source(if escaped {
                    SourceReport::Cancelled
                } else {
                    SourceReport::Refused
                }));
            } else {
                shared.report(Report::Source(SourceReport::Action(drop_operation(
                    operation,
                ))));
                shared.report(Report::Source(SourceReport::Dropped));
                shared.report(Report::Source(SourceReport::Finished));
            }
        }
    }
);

/// A window's view, our view over it, and the extra types its app registered.
type Views = (Retained<NSView>, Retained<DropView>, Vec<Arc<str>>);

pub(super) struct Mac {
    main: MainThreadMarker,
    shared: Rc<RefCell<Shared>>,
    views: HashMap<HostWindowId, Views>,
    source: Retained<DragSource>,
}

impl Drop for Mac {
    fn drop(&mut self) {
        for (_, view, _) in self.views.values() {
            view.removeFromSuperview();
        }
    }
}

impl Mac {
    pub(super) fn new(waker: &Waker) -> Option<Self> {
        let main = MainThreadMarker::new()?;
        let shared = Rc::new(RefCell::new(Shared {
            waker: waker.clone(),
            reports: Vec::new(),
            offers: HashMap::new(),
            current: None,
            next_offer: 0,
            dragging: None,
        }));
        let source = DragSource::alloc(main).set_ivars(SourceIvars {
            shared: Rc::clone(&shared),
        });
        // SAFETY: NSObject's initializer, on the allocated subclass.
        let source: Retained<DragSource> = unsafe { msg_send![super(source), init] };
        Some(Self {
            main,
            shared,
            views: HashMap::new(),
            source,
        })
    }

    /// Take drops on `window`, as `id`.
    pub(super) fn open(&mut self, id: HostWindowId, window: &Arc<Window>) {
        let Some(content) = content_view(window) else {
            return;
        };
        let view = DropView::new(self.main, content.bounds(), id, Rc::clone(&self.shared));
        view.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        content.addSubview(&view);
        // Registered once in the window: a view registered before that may never hear a drag.
        register(&view, &[]);
        self.views.insert(id, (content, view, Vec::new()));
    }

    /// Stop taking drops on a closed window.
    pub(super) fn close(&mut self, id: HostWindowId) {
        if let Some((_, view, _)) = self.views.remove(&id) {
            view.removeFromSuperview();
        }
    }

    /// What arrived since the last call.
    pub(super) fn dispatch(&mut self) -> Vec<Report> {
        std::mem::take(&mut self.shared.borrow_mut().reports)
    }

    /// The native side of a drop, sending data read for it to `data`.
    pub(super) fn backend<'a>(
        &'a mut self,
        data: &'a Sender<super::Read>,
        waker: &'a Waker,
    ) -> NativeDrop<'a> {
        NativeDrop {
            mac: self,
            data,
            waker,
        }
    }
}

/// The view winit draws `window` into.
fn content_view(window: &Window) -> Option<Retained<NSView>> {
    let RawWindowHandle::AppKit(handle) = window.window_handle().ok()?.as_raw() else {
        return None;
    };
    // SAFETY: winit's view, alive while the window is; retained here.
    unsafe { Retained::retain(handle.ns_view.as_ptr().cast::<NSView>()) }
}

/// Take files, text, and `extra` types on `view`.
fn register(view: &NSView, extra: &[Arc<str>]) {
    // SAFETY: AppKit's constant pasteboard type names.
    let mut types: Vec<Retained<NSPasteboardType>> = unsafe {
        vec![
            NSPasteboardTypeFileURL.copy(),
            NSPasteboardTypeString.copy(),
        ]
    };
    types.extend(
        extra
            .iter()
            .map(|mime| NSString::from_str(&named_type(mime))),
    );
    view.registerForDraggedTypes(&NSArray::from_retained_slice(&types));
}

/// The pasteboard type for a MIME type of its own.
fn named_type(mime: &str) -> String {
    let mut name = String::from(MIME_TYPE_PREFIX);
    for byte in mime.bytes() {
        if byte.is_ascii_alphanumeric() {
            name.push(char::from(byte));
        } else {
            let _ = write!(name, "-{byte:02x}");
        }
    }
    name
}

/// The MIME type a pasteboard type of ours names.
fn mime_of(name: &str) -> Option<String> {
    let encoded = name.strip_prefix(MIME_TYPE_PREFIX)?;
    let mut bytes = Vec::with_capacity(encoded.len());
    let mut rest = encoded.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        if byte == b'-' {
            let hex = std::str::from_utf8(tail.get(..2)?).ok()?;
            bytes.push(u8::from_str_radix(hex, 16).ok()?);
            rest = &tail[2..];
        } else {
            bytes.push(byte);
            rest = tail;
        }
    }
    String::from_utf8(bytes).ok()
}

/// The MIME types `pasteboard` offers, each with where to read it.
fn formats(pasteboard: &NSPasteboard) -> Vec<(Arc<str>, Format)> {
    let mut found: Vec<(Arc<str>, Format)> = Vec::new();
    let mut add = |mime: &str, format: Format| {
        if !found.iter().any(|(known, _)| &**known == mime) {
            found.push((mime.into(), format));
        }
    };
    let Some(types) = pasteboard.types() else {
        return found;
    };
    // SAFETY: AppKit's constant pasteboard type names.
    let (file_url, string) = unsafe { (NSPasteboardTypeFileURL, NSPasteboardTypeString) };
    for name in &types {
        if &*name == file_url {
            add(URI_LIST, Format::Files);
        } else if &*name == string {
            for mime in PLAIN_TEXT {
                add(mime, Format::Text);
            }
        } else if let Some(mime) = mime_of(&name.to_string()) {
            add(&mime, Format::Named);
        }
    }
    found
}

/// Read `mime` from `pasteboard`.
fn read(pasteboard: &NSPasteboard, mime: &str, format: Format) -> Result<Vec<u8>, ErrorCode> {
    let bytes = match format {
        Format::Files => {
            let items = pasteboard.pasteboardItems().ok_or(ErrorCode::Io)?;
            let mut list = String::new();
            for item in &items {
                // SAFETY: AppKit's constant pasteboard type name.
                let Some(url) = item.stringForType(unsafe { NSPasteboardTypeFileURL }) else {
                    continue;
                };
                // Finder hands out file reference URLs; the path URL names the file.
                let Some(path) = NSURL::URLWithString(&url)
                    .and_then(|url| url.filePathURL())
                    .and_then(|url| crate::open_documents::local_path(&url))
                else {
                    continue;
                };
                if let Some(uri) = file_uri(&path) {
                    list.push_str(&uri);
                    list.push_str("\r\n");
                }
            }
            list.into_bytes()
        }
        Format::Text => {
            // SAFETY: AppKit's constant pasteboard type name.
            let text = pasteboard.stringForType(unsafe { NSPasteboardTypeString });
            text.ok_or(ErrorCode::Io)?.to_string().into_bytes()
        }
        Format::Named => {
            let name = NSString::from_str(&named_type(mime));
            pasteboard.dataForType(&name).ok_or(ErrorCode::Io)?.to_vec()
        }
    };
    if bytes.len() > MAX_READ {
        return Err(ErrorCode::TooBig);
    }
    Ok(bytes)
}

/// What a drop onto us may do, of what the source allows: copy only. The system settles the drop
/// when `performDragOperation:` returns, before the app has read the data or finished the drop,
/// and a source told of a move deletes its original.
fn incoming(mask: NSDragOperation) -> NSDragOperation {
    mask & (NSDragOperation::Copy | NSDragOperation::Generic)
}

fn operations(mask: NSDragOperation) -> DropOperations {
    DropOperations {
        copy: mask.intersects(NSDragOperation::Copy | NSDragOperation::Generic),
        move_: mask.contains(NSDragOperation::Move),
    }
}

fn drop_operation(operation: NSDragOperation) -> DropOperation {
    if operation.contains(NSDragOperation::Move) {
        DropOperation::Move
    } else if operation.intersects(NSDragOperation::Copy | NSDragOperation::Generic) {
        DropOperation::Copy
    } else {
        DropOperation::None
    }
}

/// The operation of `mask`, what the source allows, that carries out `operation`. A copy is the
/// source's `Generic` when it allows no `Copy`, as a source can while Command is held.
fn native(operation: DropOperation, mask: NSDragOperation) -> NSDragOperation {
    let candidates: &[NSDragOperation] = match operation {
        DropOperation::Copy => &[NSDragOperation::Copy, NSDragOperation::Generic],
        DropOperation::Move => &[NSDragOperation::Move],
        DropOperation::None => &[],
    };
    candidates
        .iter()
        .copied()
        .find(|candidate| mask.contains(*candidate))
        .unwrap_or(NSDragOperation::None)
}

/// The pasteboard items for a drag out: the data sent ahead, and each local file of a
/// `text/uri-list` as an item of its own.
fn items(source: &Source) -> Vec<Retained<NSPasteboardItem>> {
    let first = NSPasteboardItem::new();
    let mut files = Vec::new();
    let mut offered = false;
    for (index, mime) in source.mimes.iter().enumerate() {
        // The app answers requests too late for AppKit, which asks while the drop happens: only
        // what was sent ahead is offered.
        let Some(bytes) = source.sent(index) else {
            continue;
        };
        let name = NSString::from_str(&named_type(mime));
        offered |= first.setData_forType(&NSData::with_bytes(bytes), &name);
        if &**mime == URI_LIST {
            files.extend(
                parse_uri_list(bytes)
                    .iter()
                    .filter(|uri| file_uri_path(uri).is_some())
                    .map(|uri| NSString::from_str(uri)),
            );
        }
        if PLAIN_TEXT.contains(&&**mime)
            && let Ok(text) = std::str::from_utf8(bytes)
        {
            // SAFETY: AppKit's constant pasteboard type name.
            offered |= first
                .setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString });
        }
    }
    let mut items = Vec::new();
    let mut files = files.into_iter();
    if let Some(url) = files.next() {
        // SAFETY: AppKit's constant pasteboard type name.
        offered |= first.setString_forType(&url, unsafe { NSPasteboardTypeFileURL });
    }
    if offered {
        items.push(first);
    }
    for url in files {
        let item = NSPasteboardItem::new();
        // SAFETY: AppKit's constant pasteboard type name.
        if item.setString_forType(&url, unsafe { NSPasteboardTypeFileURL }) {
            items.push(item);
        }
    }
    items
}

/// `image` as an `NSImage` of `scale` pixels per point.
fn ns_image(image: &Image, scale: f64) -> Option<Retained<NSImage>> {
    let mut png = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png, image.width, image.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(&image.pixels).ok()?;
    }
    let ns = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(&png))?;
    ns.setSize(NSSize::new(
        f64::from(image.width) / scale,
        f64::from(image.height) / scale,
    ));
    Some(ns)
}

/// A mouse event to start a drag from: the current one when it is the held button's, or one
/// made at the pointer.
fn drag_event(main: MainThreadMarker, window: &NSWindow) -> Option<Retained<NSEvent>> {
    let current = NSApplication::sharedApplication(main).currentEvent();
    if let Some(event) = current.as_ref().filter(|event| {
        matches!(
            event.r#type(),
            NSEventType::LeftMouseDown | NSEventType::LeftMouseDragged
        )
    }) {
        return Some(event.clone());
    }
    NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        NSEventType::LeftMouseDragged,
        window.mouseLocationOutsideOfEventStream(),
        NSEventModifierFlags::empty(),
        current.map_or(0.0, |event| event.timestamp()),
        window.windowNumber(),
        None,
        0,
        1,
        1.0,
    )
}

pub(super) struct NativeDrop<'a> {
    mac: &'a mut Mac,
    data: &'a Sender<super::Read>,
    waker: &'a Waker,
}

impl Backend for NativeDrop<'_> {
    fn answer(&mut self, offer: OfferId, operation: DropOperation, _: Option<&str>) {
        if let Some(found) = self.mac.shared.borrow_mut().offers.get_mut(&offer) {
            found.operation = operation;
        }
    }

    fn read(&mut self, offer: OfferId, index: u32, mime: &str) -> Result<(), DndError> {
        let shared = self.mac.shared.borrow();
        let found = shared
            .offers
            .get(&offer)
            .ok_or_else(|| DndError::new(ErrorCode::Invalid))?;
        let at = found
            .formats
            .iter()
            .position(|(offered, _)| &**offered == mime)
            .ok_or_else(|| DndError::new(ErrorCode::NotFound))?;
        let read = found
            .read
            .as_ref()
            .and_then(|read| read.get(at))
            .ok_or_else(|| DndError::new(ErrorCode::Invalid))?;
        let chunks = match read {
            Ok(bytes) => vec![Chunk::Bytes(bytes.clone()), Chunk::End],
            Err(code) => vec![Chunk::Failed(DndError::new(code.clone()))],
        };
        for chunk in chunks {
            let _ = self.data.send((offer, index, chunk));
        }
        self.waker.wake();
        Ok(())
    }

    fn finish(&mut self, offer: OfferId, _: DropOperation, _: bool) {
        // AppKit took the answer at the drop; only the data read for it is left.
        let mut shared = self.mac.shared.borrow_mut();
        shared.offers.remove(&offer);
        shared.current.take_if(|(current, ..)| *current == offer);
    }

    fn start_drag(&mut self, source: &Source) -> Result<(), DndError> {
        let (view, _, _) = self
            .mac
            .views
            .get(&source.window)
            .ok_or_else(|| DndError::new(ErrorCode::Invalid))?;
        let window = view
            .window()
            .ok_or_else(|| DndError::new(ErrorCode::Invalid))?;
        let items = items(source);
        if items.is_empty() {
            return Err(DndError::with_description(
                ErrorCode::NotFound,
                "macOS drags carry only data sent ahead",
            ));
        }
        let event =
            drag_event(self.mac.main, &window).ok_or_else(|| DndError::new(ErrorCode::Invalid))?;
        let scale = window.backingScaleFactor();
        let image = source.image(0).and_then(|image| ns_image(image, scale));
        // The image's top-left corner at the pointer, as on other platforms.
        let pointer = view.convertPoint_fromView(event.locationInWindow(), None);
        let size = image
            .as_ref()
            .map_or(NSSize::new(1.0, 1.0), |image| image.size());
        let y = if view.isFlipped() {
            pointer.y
        } else {
            pointer.y - size.height
        };
        let frame = NSRect::new(NSPoint::new(pointer.x, y), size);
        let dragging: Vec<Retained<NSDraggingItem>> = items
            .iter()
            .enumerate()
            .map(|(at, item)| {
                let dragging = NSDraggingItem::initWithPasteboardWriter(
                    NSDraggingItem::alloc(),
                    ProtocolObject::from_ref(&**item),
                );
                let contents = image.as_ref().filter(|_| at == 0);
                // SAFETY: the contents are an NSImage or nothing, as AppKit expects.
                unsafe {
                    dragging.setDraggingFrame_contents(
                        frame,
                        contents.map(|image| -> &objc2::runtime::AnyObject { image }),
                    );
                }
                dragging
            })
            .collect();
        let mut mask = NSDragOperation::None;
        if source.operations.copy {
            mask |= NSDragOperation::Copy;
        }
        if source.operations.move_ {
            mask |= NSDragOperation::Move;
        }
        self.mac.shared.borrow_mut().dragging = Some(mask);
        let session = view.beginDraggingSessionWithItems_event_source(
            &NSArray::from_retained_slice(&dragging),
            &event,
            ProtocolObject::from_ref(&*self.mac.source),
        );
        session.setAnimatesToStartingPositionsOnCancelOrFail(false);
        Ok(())
    }

    fn show_image(&mut self, _: Option<&Image>) {
        // The session keeps the image it started with.
    }

    fn cancel_drag(&mut self) {
        // AppKit has no way to end a session early; its end reports nothing to the app.
        self.mac.shared.borrow_mut().dragging = None;
    }

    fn accept(&mut self, window: HostWindowId, mimes: &[Arc<str>]) {
        if let Some((_, view, registered)) = self.mac.views.get_mut(&window)
            && registered.as_slice() != mimes
        {
            register(view, mimes);
            *registered = mimes.to_vec();
        }
    }
}

#[cfg(test)]
mod tests {
    use objc2_app_kit::NSDragOperation;
    use tui_lipan::dnd::DropOperation;

    use super::{incoming, mime_of, named_type, native, operations};

    /// A copy the app takes is answered with an operation the source allows, `Generic` from one
    /// that allows only that, so the drop is not refused.
    #[test]
    fn a_copy_is_answered_with_what_the_source_allows() {
        let generic = NSDragOperation::Generic;
        assert_eq!(native(DropOperation::Copy, generic), generic);
        assert_eq!(
            native(DropOperation::Copy, NSDragOperation::Copy | generic),
            NSDragOperation::Copy
        );
        assert_eq!(native(DropOperation::Move, generic), NSDragOperation::None);
        assert_eq!(
            native(DropOperation::Move, NSDragOperation::Move | generic),
            NSDragOperation::Move
        );
        assert_eq!(native(DropOperation::None, generic), NSDragOperation::None);
    }

    /// A drop onto us is never a move: the source would delete its original before the app has
    /// the data.
    #[test]
    fn a_drop_onto_a_window_is_a_copy() {
        let either = incoming(NSDragOperation::Copy | NSDragOperation::Move);
        assert!(!operations(either).move_);
        assert_eq!(native(DropOperation::Move, either), NSDragOperation::None);
        assert_eq!(incoming(NSDragOperation::Move), NSDragOperation::None);
    }

    #[test]
    fn a_mime_type_survives_its_pasteboard_name() {
        let name = named_type("application/x-rozi-pane");
        assert_eq!(name, "dev.tui-lipan.mime.application-2fx-2drozi-2dpane");
        assert_eq!(mime_of(&name).as_deref(), Some("application/x-rozi-pane"));
        assert_eq!(mime_of("public.utf8-plain-text"), None);
    }
}
