//! Windows drag and drop through OLE: an `IDropTarget` on each window, `DoDragDrop` for drags out.
//!
//! OLE calls a drop target on the UI thread, from inside the message loop, and wants each answer
//! at once. The target answers with what the app said last and queues a report; the app's newer
//! answer reaches the next `DragOver`, which OLE sends while the pointer moves and every few dozen
//! milliseconds while it rests. Each offered type is read during `Drop`: the source's data object
//! need not outlive it.
//!
//! `DoDragDrop` runs a modal loop until the drop. It starts from a message to a window of our own,
//! outside winit's event handler, so winit keeps delivering events inside the loop. Winit sends
//! no `about_to_wait` there, so the host runs its loop pass from wake-ups while [`Windows::modal`]
//! holds, and a timer wakes it for animations.

#![allow(unsafe_code)]
// The expansion of `windows::core::implement`.
#![allow(clippy::inline_always, clippy::ref_as_ptr)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::Sender;

use tui_lipan::dnd::{
    DndError, DropOperation, DropOperations, ErrorCode, URI_LIST, file_uri, file_uri_path,
    parse_uri_list,
};
use tui_lipan::host::HostWindowId;
use windows::Win32::Foundation::{
    COLORREF, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, GlobalFree,
    HGLOBAL, HWND, LPARAM, LRESULT, POINT, POINTL, S_OK, SIZE, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateDIBSection, DIB_RGB_COLORS, DeleteObject,
    ScreenToClient,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, DATADIR_GET, DVASPECT_CONTENT, FORMATETC, IDataObject,
    IStream, STATFLAG_NONAME, STATSTG, STGMEDIUM, STGMEDIUM_0, STREAM_SEEK_SET, TYMED_HGLOBAL,
    TYMED_ISTREAM,
};
use windows::Win32::System::DataExchange::{GetClipboardFormatNameW, RegisterClipboardFormatW};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Ole::{
    CF_HDROP, CF_UNICODETEXT, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_NONE,
    DoDragDrop, IDropSource, IDropSource_Impl, IDropTarget, IDropTarget_Impl, OleInitialize,
    RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop,
};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::{
    CLSID_DragDropHelper, DROPFILES, DragQueryFileW, HDROP, IDragSourceHelper, IDropTargetHelper,
    SHCreateDataObject, SHCreateMemStream, SHDRAGIMAGE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_MESSAGE, KillTimer, PostMessageW,
    RegisterClassW, SetTimer, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_TIMER, WNDCLASSW,
};
use windows::core::{BOOL, HRESULT, PCWSTR, Ref, implement, w};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::Window;

use super::core::{Backend, Chunk, OfferId};
use super::drag::{Image, Source, SourceReport};
use crate::host::Waker;
use crate::input::Pointer;

/// The most a single dropped type keeps.
const MAX_READ: usize = 64 * 1024 * 1024;
/// How often a drag out wakes the app, for its animations.
const FRAME_MS: u32 = 16;
const START_DRAG: u32 = WM_APP + 1;
/// The largest drag image, each way: the shell fades a larger one out with distance from the
/// pointer.
const MAX_IMAGE: u32 = 256;
const PLAIN_TEXT: [&str; 2] = ["text/plain;charset=utf-8", "text/plain"];

/// What the drop targets and the drag source reported, in order.
pub(super) enum Report {
    Enter {
        window: HostWindowId,
        offer: OfferId,
        position: Pointer,
        operations: DropOperations,
        mimes: Vec<Arc<str>>,
    },
    Motion {
        position: Pointer,
        operations: DropOperations,
    },
    Leave,
    Drop,
    /// About the drag out of one of our windows.
    Source(SourceReport),
}

/// A drag over one of our windows: its types as clipboard formats, and what the app answered.
struct Offer {
    data: IDataObject,
    formats: Vec<(Arc<str>, u16)>,
    effect: DROPEFFECT,
    /// The type the app said it would take.
    mime: Option<Arc<str>>,
    /// Each type read at the drop.
    read: Option<Vec<Result<Vec<u8>, ErrorCode>>>,
}

/// What the OLE callbacks and the loop share, on the UI thread.
struct Shared {
    waker: Waker,
    reports: Vec<Report>,
    offers: HashMap<OfferId, Offer>,
    /// The drag over one of our windows, and where it last was.
    current: Option<(OfferId, Pointer, DropOperations)>,
    next_offer: OfferId,
    /// A drag out waiting for the message that starts it, with the effects it allows.
    pending: Option<(IDataObject, DROPEFFECT)>,
    /// A drag out is under way.
    modal: bool,
    cancel: bool,
}

impl Shared {
    fn report(&mut self, report: Report) {
        self.reports.push(report);
        self.waker.wake();
    }
}

thread_local! {
    /// The shared state, for the window procedure of the message window.
    static SHARED: RefCell<Option<Rc<RefCell<Shared>>>> = const { RefCell::new(None) };
}

pub(super) struct Windows {
    shared: Rc<RefCell<Shared>>,
    /// Receives the message that starts a drag out.
    messages: HWND,
    /// Shows the drag image of another app over our windows, and ours beside the pointer.
    helper: Option<IDropTargetHelper>,
    hwnds: HashMap<HostWindowId, HWND>,
}

impl Drop for Windows {
    fn drop(&mut self) {
        for hwnd in self.hwnds.values() {
            // SAFETY: each window was registered by `open` and is still alive or already gone.
            let _ = unsafe { RevokeDragDrop(*hwnd) };
        }
        // SAFETY: the message window is ours, made on this thread.
        let _ = unsafe { DestroyWindow(self.messages) };
        SHARED.with_borrow_mut(|shared| *shared = None);
    }
}

impl Windows {
    /// Set up OLE drag and drop on this thread, the UI thread.
    pub(super) fn new(waker: &Waker) -> Option<Self> {
        // SAFETY: the UI thread is single-threaded; winit asks for the same apartment.
        unsafe { OleInitialize(None) }.ok()?;
        let class = w!("tui-lipan-drag-and-drop");
        let attributes = WNDCLASSW {
            lpfnWndProc: Some(window_procedure),
            lpszClassName: class,
            ..Default::default()
        };
        // SAFETY: the class names a static procedure; registering it twice fails harmlessly.
        unsafe { RegisterClassW(&raw const attributes) };
        // SAFETY: a message-only window of the class above, owned by this thread.
        let messages = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class,
                PCWSTR::null(),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .ok()?;
        // SAFETY: OLE is initialized on this thread.
        let helper =
            unsafe { CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER) }.ok();
        let shared = Rc::new(RefCell::new(Shared {
            waker: waker.clone(),
            reports: Vec::new(),
            offers: HashMap::new(),
            current: None,
            next_offer: 0,
            pending: None,
            modal: false,
            cancel: false,
        }));
        SHARED.with_borrow_mut(|slot| *slot = Some(Rc::clone(&shared)));
        Some(Self {
            shared,
            messages,
            helper,
            hwnds: HashMap::new(),
        })
    }

    /// Take drops on `window`, as `id`. Winit's own file drops must be off for it.
    pub(super) fn open(&mut self, id: HostWindowId, window: &Arc<Window>) {
        let Some(hwnd) = hwnd(window) else {
            return;
        };
        let target: IDropTarget = Target {
            window: id,
            hwnd,
            shared: Rc::clone(&self.shared),
            helper: self.helper.clone(),
        }
        .into();
        // SAFETY: the window is alive and belongs to this thread, where OLE is initialized.
        if unsafe { RegisterDragDrop(hwnd, &target) }.is_ok() {
            self.hwnds.insert(id, hwnd);
        }
    }

    /// Stop taking drops on a closed window.
    pub(super) fn close(&mut self, id: HostWindowId) {
        if let Some(hwnd) = self.hwnds.remove(&id) {
            // SAFETY: registered by `open`; revoking a destroyed window fails harmlessly.
            let _ = unsafe { RevokeDragDrop(hwnd) };
        }
    }

    /// Whether a drag out runs its modal loop, inside which the host must run its own passes.
    pub(super) fn modal(&self) -> bool {
        self.shared.borrow().modal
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
            windows: self,
            data,
            waker,
        }
    }
}

/// `window`'s handle.
fn hwnd(window: &Window) -> Option<HWND> {
    let RawWindowHandle::Win32(handle) = window.window_handle().ok()?.as_raw() else {
        return None;
    };
    Some(HWND(handle.hwnd.get() as *mut _))
}

extern "system" fn window_procedure(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        START_DRAG => {
            if let Some(shared) = SHARED.with_borrow(Clone::clone) {
                run_drag(hwnd, &shared);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if let Some(shared) = SHARED.with_borrow(Clone::clone) {
                shared.borrow().waker.wake();
            }
            LRESULT(0)
        }
        // SAFETY: the default procedure for our own window.
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

/// Run the pending drag out to its end. No borrow of `shared` is held across the modal loop:
/// our own drop targets borrow it from inside.
fn run_drag(hwnd: HWND, shared: &Rc<RefCell<Shared>>) {
    let Some((data, effects)) = shared.borrow_mut().pending.take() else {
        return;
    };
    {
        let mut state = shared.borrow_mut();
        state.modal = true;
        state.cancel = false;
    }
    // SAFETY: a timer on our own window, killed below.
    unsafe { SetTimer(Some(hwnd), 1, FRAME_MS, None) };
    let source: IDropSource = DragSource {
        shared: Rc::clone(shared),
        effect: RefCell::new(None),
    }
    .into();
    let mut effect = DROPEFFECT_NONE;
    // SAFETY: on the UI thread, with OLE initialized, while the button that started it is held.
    let result = unsafe { DoDragDrop(&data, &source, effects, &raw mut effect) };
    // SAFETY: set above.
    let _ = unsafe { KillTimer(Some(hwnd), 1) };
    let mut state = shared.borrow_mut();
    state.modal = false;
    if result == DRAGDROP_S_DROP && effect != DROPEFFECT_NONE {
        state.report(Report::Source(SourceReport::Action(operation(effect))));
        state.report(Report::Source(SourceReport::Dropped));
        state.report(Report::Source(SourceReport::Finished));
    } else {
        state.report(Report::Source(SourceReport::Cancelled));
    }
}

#[implement(IDropSource)]
struct DragSource {
    shared: Rc<RefCell<Shared>>,
    /// The effect last reported, so each change is reported once.
    effect: RefCell<Option<DROPEFFECT>>,
}

impl IDropSource_Impl for DragSource_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        if escape.as_bool() || self.shared.borrow().cancel {
            DRAGDROP_S_CANCEL
        } else if keys.0 & MK_LBUTTON.0 == 0 {
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }

    fn GiveFeedback(&self, effect: DROPEFFECT) -> HRESULT {
        if self.effect.replace(Some(effect)) != Some(effect) {
            self.shared
                .borrow_mut()
                .report(Report::Source(SourceReport::Action(operation(effect))));
        }
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

#[implement(IDropTarget)]
struct Target {
    window: HostWindowId,
    hwnd: HWND,
    shared: Rc<RefCell<Shared>>,
    helper: Option<IDropTargetHelper>,
}

impl Target {
    fn position(&self, point: &POINTL) -> Pointer {
        let mut point = POINT {
            x: point.x,
            y: point.y,
        };
        // SAFETY: our window, alive while registered.
        let _ = unsafe { ScreenToClient(self.hwnd, &raw mut point) };
        Pointer {
            x: f64::from(point.x),
            y: f64::from(point.y),
        }
    }

    /// The app's answer for the drag over us, within what the source allows.
    fn effect(&self, allowed: DROPEFFECT) -> DROPEFFECT {
        let shared = self.shared.borrow();
        let effect = shared
            .current
            .and_then(|(offer, ..)| shared.offers.get(&offer))
            .map_or(DROPEFFECT_NONE, |offer| offer.effect);
        DROPEFFECT(effect.0 & incoming(allowed).0)
    }
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(
        &self,
        data: Ref<IDataObject>,
        _: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let data = data.ok()?.clone();
        // SAFETY: OLE passes a valid effect to answer through.
        let allowed = unsafe { *effect };
        let position = self.position(point);
        let formats = formats(&data);
        {
            let mut shared = self.shared.borrow_mut();
            let offer = shared.next_offer;
            shared.next_offer += 1;
            let mimes = formats.iter().map(|(mime, _)| Arc::clone(mime)).collect();
            shared.offers.insert(
                offer,
                Offer {
                    data: data.clone(),
                    formats,
                    effect: DROPEFFECT_NONE,
                    mime: None,
                    read: None,
                },
            );
            let operations = operations(incoming(allowed));
            shared.current = Some((offer, position, operations));
            shared.report(Report::Enter {
                window: self.window,
                offer,
                position,
                operations,
                mimes,
            });
        }
        // SAFETY: as above.
        unsafe { *effect = DROPEFFECT_NONE };
        if let Some(helper) = &self.helper {
            let point = POINT {
                x: point.x,
                y: point.y,
            };
            // SAFETY: the helper draws the source's image over our window.
            let _ = unsafe { helper.DragEnter(self.hwnd, &data, &raw const point, allowed) };
        }
        Ok(())
    }

    fn DragOver(
        &self,
        _: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        // SAFETY: OLE passes a valid effect to answer through.
        let allowed = unsafe { *effect };
        let position = self.position(point);
        let operations = operations(incoming(allowed));
        {
            let mut shared = self.shared.borrow_mut();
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
        let answer = self.effect(allowed);
        // SAFETY: as above.
        unsafe { *effect = answer };
        if let Some(helper) = &self.helper {
            let point = POINT {
                x: point.x,
                y: point.y,
            };
            // SAFETY: as in `DragEnter`.
            let _ = unsafe { helper.DragOver(&raw const point, answer) };
        }
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        {
            let mut shared = self.shared.borrow_mut();
            if shared.current.take().is_some() {
                shared.report(Report::Leave);
            }
        }
        if let Some(helper) = &self.helper {
            // SAFETY: as in `DragEnter`.
            let _ = unsafe { helper.DragLeave() };
        }
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<IDataObject>,
        _: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        // SAFETY: OLE passes a valid effect to answer through.
        let allowed = unsafe { *effect };
        let mut answer = self.effect(allowed);
        let position = self.position(point);
        {
            let mut shared = self.shared.borrow_mut();
            let current = shared.current.take();
            if current.is_some() && answer == DROPEFFECT_NONE {
                // The source hears that the drop was refused; so does the app.
                shared.report(Report::Leave);
            } else if let Some((offer, last, operations)) = current
                && let Some(found) = shared.offers.get_mut(&offer)
            {
                let read: Vec<_> = found
                    .formats
                    .iter()
                    .map(|(_, format)| read(&found.data, *format))
                    .collect();
                // Taking a type that could not be read is no drop, whatever the app answered.
                let unreadable = found.mime.as_ref().is_some_and(|mime| {
                    found
                        .formats
                        .iter()
                        .zip(&read)
                        .any(|((offered, _), read)| offered == mime && read.is_err())
                });
                if unreadable {
                    answer = DROPEFFECT_NONE;
                }
                found.read = Some(read);
                if last != position {
                    shared.report(Report::Motion {
                        position,
                        operations,
                    });
                }
                shared.report(Report::Drop);
            }
        }
        // SAFETY: as above.
        unsafe { *effect = answer };
        if let Some(helper) = &self.helper {
            let point = POINT {
                x: point.x,
                y: point.y,
            };
            // SAFETY: as in `DragEnter`.
            let _ = unsafe { helper.Drop(data.ok()?, &raw const point, answer) };
        }
        Ok(())
    }
}

/// The MIME types `data` offers, each with the clipboard format to read it from.
fn formats(data: &IDataObject) -> Vec<(Arc<str>, u16)> {
    let mut found: Vec<(Arc<str>, u16)> = Vec::new();
    let mut add = |mime: &str, format: u16| {
        if !found.iter().any(|(known, _)| &**known == mime) {
            found.push((mime.into(), format));
        }
    };
    // SAFETY: a live data object, enumerated on this thread.
    let Ok(formats) = (unsafe { data.EnumFormatEtc(DATADIR_GET.0 as u32) }) else {
        return found;
    };
    loop {
        let mut format = [FORMATETC::default()];
        let mut fetched = 0;
        // SAFETY: room for one format.
        if unsafe { formats.Next(&mut format, Some(&raw mut fetched)) } != S_OK || fetched == 0 {
            break;
        }
        let [format] = format;
        if format.tymed & medium(format.cfFormat) == 0 {
            continue;
        }
        match format.cfFormat {
            format if format == CF_HDROP.0 => add(URI_LIST, format),
            format if format == CF_UNICODETEXT.0 => {
                for mime in PLAIN_TEXT {
                    add(mime, format);
                }
            }
            format => {
                let mut name = [0u16; 256];
                // SAFETY: a buffer of the size given.
                let length = unsafe { GetClipboardFormatNameW(u32::from(format), &mut name) };
                let length = usize::try_from(length).unwrap_or(0);
                let name = String::from_utf16_lossy(&name[..length]);
                // Registered formats named like MIME types are offered as those types.
                if name.contains('/') && !name.contains(char::is_whitespace) {
                    add(&name, format);
                }
            }
        }
    }
    found
}

/// The media `format` is read from: global memory for the standard formats, and for a registered
/// type also a stream, which alone knows its exact length. A global block may be larger than
/// what was put in it.
fn medium(format: u16) -> u32 {
    if format == CF_HDROP.0 || format == CF_UNICODETEXT.0 {
        TYMED_HGLOBAL.0 as u32
    } else {
        (TYMED_HGLOBAL.0 | TYMED_ISTREAM.0) as u32
    }
}

/// Read `format` from `data`, text as UTF-8 and files as a `text/uri-list`.
fn read(data: &IDataObject, format: u16) -> Result<Vec<u8>, ErrorCode> {
    let request = FORMATETC {
        cfFormat: format,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: medium(format),
    };
    // SAFETY: a live data object, asked for media we read below.
    let mut medium = unsafe { data.GetData(&raw const request) }.map_err(|_| ErrorCode::Io)?;
    let bytes = if medium.tymed == TYMED_ISTREAM.0 as u32 {
        // SAFETY: the medium holds a stream, as its tymed says.
        match unsafe { &*medium.u.pstm } {
            Some(stream) => stream_bytes(stream),
            None => Err(ErrorCode::Io),
        }
    } else if medium.tymed == TYMED_HGLOBAL.0 as u32 {
        // SAFETY: the medium holds global memory, as its tymed says.
        let global = unsafe { medium.u.hGlobal };
        if format == CF_HDROP.0 {
            Ok(file_list(global))
        } else {
            global_bytes(global).map(|bytes| {
                if format == CF_UNICODETEXT.0 {
                    text_from_wide(&bytes)
                } else {
                    bytes
                }
            })
        }
    } else {
        Err(ErrorCode::Io)
    };
    // SAFETY: the medium came from `GetData` and is released once.
    unsafe { ReleaseStgMedium(&raw mut medium) };
    let bytes = bytes?;
    if bytes.len() > MAX_READ {
        return Err(ErrorCode::TooBig);
    }
    Ok(bytes)
}

/// Everything in `stream`, from its start.
fn stream_bytes(stream: &IStream) -> Result<Vec<u8>, ErrorCode> {
    let mut stat = STATSTG::default();
    // SAFETY: a live stream, asked for its size and no name.
    unsafe { stream.Stat(&raw mut stat, STATFLAG_NONAME) }.map_err(|_| ErrorCode::Io)?;
    let size = usize::try_from(stat.cbSize).map_err(|_| ErrorCode::TooBig)?;
    if size > MAX_READ {
        return Err(ErrorCode::TooBig);
    }
    // SAFETY: as above.
    unsafe { stream.Seek(0, STREAM_SEEK_SET, None) }.map_err(|_| ErrorCode::Io)?;
    let mut bytes = vec![0u8; size];
    let mut filled = 0;
    while filled < size {
        let mut read = 0u32;
        let want = u32::try_from(size - filled).unwrap_or(u32::MAX);
        // SAFETY: room for `want` bytes past `filled`.
        let result = unsafe {
            stream.Read(
                bytes[filled..].as_mut_ptr().cast(),
                want,
                Some(&raw mut read),
            )
        };
        if result.is_err() || read == 0 {
            break;
        }
        filled += read as usize;
    }
    if filled != size {
        return Err(ErrorCode::Io);
    }
    Ok(bytes)
}

/// The bytes of a global memory block.
fn global_bytes(global: HGLOBAL) -> Result<Vec<u8>, ErrorCode> {
    // SAFETY: a valid global from a medium; locked only while copied.
    unsafe {
        let size = GlobalSize(global);
        if size > MAX_READ {
            return Err(ErrorCode::TooBig);
        }
        let pointer = GlobalLock(global);
        if pointer.is_null() {
            return Err(ErrorCode::Io);
        }
        let bytes = std::slice::from_raw_parts(pointer.cast::<u8>(), size).to_vec();
        let _ = GlobalUnlock(global);
        Ok(bytes)
    }
}

/// UTF-16 text up to its terminator, as UTF-8.
fn text_from_wide(bytes: &[u8]) -> Vec<u8> {
    let wide: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .take_while(|&unit| unit != 0)
        .collect();
    String::from_utf16_lossy(&wide).into_bytes()
}

/// A dropped file list as a `text/uri-list`.
fn file_list(global: HGLOBAL) -> Vec<u8> {
    let drop = HDROP(global.0);
    // SAFETY: the medium's global holds a DROPFILES structure.
    let count = unsafe { DragQueryFileW(drop, u32::MAX, None) };
    let mut list = String::new();
    for index in 0..count {
        // SAFETY: as above; a null buffer asks for the length.
        let length = unsafe { DragQueryFileW(drop, index, None) } as usize;
        let mut path = vec![0u16; length + 1];
        // SAFETY: a buffer with room for the path and its terminator.
        let copied = unsafe { DragQueryFileW(drop, index, Some(&mut path)) } as usize;
        let path = std::path::PathBuf::from(String::from_utf16_lossy(&path[..copied]));
        if let Some(uri) = file_uri(&path) {
            list.push_str(&uri);
            list.push_str("\r\n");
        }
    }
    list.into_bytes()
}

/// What a drop onto us may do, of what the source allows: copy only. OLE takes the effect when
/// `Drop` returns, before the app has read the data or finished the drop, and a source told of a
/// move deletes its original, files included, of which the app got only the paths.
fn incoming(allowed: DROPEFFECT) -> DROPEFFECT {
    DROPEFFECT(allowed.0 & DROPEFFECT_COPY.0)
}

fn operations(effect: DROPEFFECT) -> DropOperations {
    DropOperations {
        copy: effect.0 & DROPEFFECT_COPY.0 != 0,
        move_: effect.0 & DROPEFFECT_MOVE.0 != 0,
    }
}

fn operation(effect: DROPEFFECT) -> DropOperation {
    if effect.0 & DROPEFFECT_MOVE.0 != 0 {
        DropOperation::Move
    } else if effect.0 & DROPEFFECT_COPY.0 != 0 {
        DropOperation::Copy
    } else {
        DropOperation::None
    }
}

fn effect(operation: DropOperation) -> DROPEFFECT {
    match operation {
        DropOperation::Copy => DROPEFFECT_COPY,
        DropOperation::Move => DROPEFFECT_MOVE,
        DropOperation::None => DROPEFFECT_NONE,
    }
}

/// Global memory holding `bytes`, to hand to a data object that frees it.
fn global(bytes: &[u8]) -> Option<HGLOBAL> {
    // SAFETY: a fresh block, written while locked.
    unsafe {
        let global = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1)).ok()?;
        let pointer = GlobalLock(global);
        if pointer.is_null() {
            let _ = GlobalFree(Some(global));
            return None;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), pointer.cast::<u8>(), bytes.len());
        let _ = GlobalUnlock(global);
        Some(global)
    }
}

/// Put `bytes` on `data` as `format`; the data object takes the memory.
fn set(data: &IDataObject, format: u16, bytes: &[u8]) -> bool {
    let Some(memory) = global(bytes) else {
        return false;
    };
    let request = FORMATETC {
        cfFormat: format,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    let medium = STGMEDIUM {
        tymed: TYMED_HGLOBAL.0 as u32,
        u: STGMEDIUM_0 { hGlobal: memory },
        pUnkForRelease: std::mem::ManuallyDrop::new(None),
    };
    // SAFETY: with `fRelease`, the data object owns the memory once this succeeds.
    if unsafe { data.SetData(&raw const request, &raw const medium, true) }.is_ok() {
        return true;
    }
    // SAFETY: not taken by the data object.
    let _ = unsafe { GlobalFree(Some(memory)) };
    false
}

/// Put `bytes` on `data` as `format`, in a stream of exactly their length.
fn set_stream(data: &IDataObject, format: u16, bytes: &[u8]) -> bool {
    // SAFETY: copies `bytes` into a new stream.
    let Some(stream) = (unsafe { SHCreateMemStream(Some(bytes)) }) else {
        return false;
    };
    let request = FORMATETC {
        cfFormat: format,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_ISTREAM.0 as u32,
    };
    let medium = STGMEDIUM {
        tymed: TYMED_ISTREAM.0 as u32,
        u: STGMEDIUM_0 {
            pstm: std::mem::ManuallyDrop::new(Some(stream)),
        },
        pUnkForRelease: std::mem::ManuallyDrop::new(None),
    };
    // SAFETY: with `fRelease`, the data object owns the stream's reference once this succeeds.
    if unsafe { data.SetData(&raw const request, &raw const medium, true) }.is_ok() {
        return true;
    }
    // SAFETY: not taken by the data object: release our reference.
    drop(std::mem::ManuallyDrop::into_inner(unsafe { medium.u.pstm }));
    false
}

/// A `CF_HDROP` block for the local files of a `text/uri-list`.
fn drop_files(list: &[u8]) -> Option<Vec<u8>> {
    let paths: Vec<_> = parse_uri_list(list)
        .iter()
        .filter_map(|uri| file_uri_path(uri))
        .collect();
    if paths.is_empty() {
        return None;
    }
    let header = DROPFILES {
        pFiles: u32::try_from(size_of::<DROPFILES>()).ok()?,
        fWide: true.into(),
        ..Default::default()
    };
    // SAFETY: DROPFILES is plain data.
    let mut bytes = unsafe {
        std::slice::from_raw_parts((&raw const header).cast::<u8>(), size_of::<DROPFILES>())
    }
    .to_vec();
    for path in paths {
        for unit in path.to_string_lossy().encode_utf16().chain([0]) {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
    }
    bytes.extend_from_slice(&0u16.to_le_bytes());
    Some(bytes)
}

fn registered(mime: &str) -> Option<u16> {
    let name: Vec<u16> = mime.encode_utf16().chain([0]).collect();
    // SAFETY: a terminated name.
    let format = unsafe { RegisterClipboardFormatW(PCWSTR(name.as_ptr())) };
    u16::try_from(format).ok().filter(|&format| format != 0)
}

/// `image` scaled down to fit in `max` pixels each way, averaging each source area with its
/// colors weighted by alpha, so that transparent pixels do not darken the edges.
fn fit(image: &Image, max: u32) -> (u32, u32, std::borrow::Cow<'_, [u8]>) {
    let (width, height) = (image.width, image.height);
    if width <= max && height <= max {
        return (width, height, std::borrow::Cow::Borrowed(&image.pixels));
    }
    let scale = f64::from(max) / f64::from(width.max(height));
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let size = |length: u32| ((f64::from(length) * scale).round() as u32).max(1);
    let (to_width, to_height) = (size(width), size(height));
    let mut out = Vec::with_capacity(to_width as usize * to_height as usize * 4);
    let span = |at: u32, to: u32, from: u32| {
        let start = u64::from(at) * u64::from(from) / u64::from(to);
        let end = (u64::from(at + 1) * u64::from(from)).div_ceil(u64::from(to));
        #[allow(clippy::cast_possible_truncation)]
        (start as usize..(end as usize).min(from as usize))
    };
    for y in 0..to_height {
        let rows = span(y, to_height, height);
        for x in 0..to_width {
            let columns = span(x, to_width, width);
            let mut sum = [0u64; 4];
            let mut count = 0u64;
            for row in rows.clone() {
                for column in columns.clone() {
                    let at = (row * width as usize + column) * 4;
                    let pixel = &image.pixels[at..at + 4];
                    let alpha = u64::from(pixel[3]);
                    for channel in 0..3 {
                        sum[channel] += u64::from(pixel[channel]) * alpha;
                    }
                    sum[3] += alpha;
                    count += 1;
                }
            }
            let alpha = sum[3];
            let color = |channel: usize| {
                u8::try_from(sum[channel].checked_div(alpha).unwrap_or(0)).unwrap_or(u8::MAX)
            };
            let mean = u8::try_from(alpha / count.max(1)).unwrap_or(u8::MAX);
            out.extend_from_slice(&[color(0), color(1), color(2), mean]);
        }
    }
    (to_width, to_height, std::borrow::Cow::Owned(out))
}

/// A drag image for the shell's drag helper: a top-down BGRA bitmap.
fn drag_image(image: &Image) -> Option<SHDRAGIMAGE> {
    let (width, height, rgba) = fit(image, MAX_IMAGE);
    let width = i32::try_from(width).ok()?;
    let height = i32::try_from(height).ok()?;
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: u32::try_from(size_of::<BITMAPINFOHEADER>()).ok()?,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    // SAFETY: a DIB section of the image's size; its bits are written below.
    let bitmap = unsafe {
        CreateDIBSection(
            None,
            &raw const info,
            DIB_RGB_COLORS,
            &raw mut bits,
            None,
            0,
        )
    }
    .ok()?;
    if bits.is_null() {
        // SAFETY: made above, never handed out.
        let _ = unsafe { DeleteObject(bitmap.into()) };
        return None;
    }
    // Straight alpha: the helper multiplies the colors by it itself.
    let pixels: Vec<u8> = rgba
        .chunks_exact(4)
        .flat_map(|rgba| [rgba[2], rgba[1], rgba[0], rgba[3]])
        .collect();
    // SAFETY: the section holds width * height 32-bit pixels, as many as `pixels`.
    unsafe { std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits.cast::<u8>(), pixels.len()) };
    Some(SHDRAGIMAGE {
        sizeDragImage: SIZE {
            cx: width,
            cy: height,
        },
        ptOffset: POINT::default(),
        hbmpDragImage: bitmap,
        crColorKey: COLORREF::default(),
    })
}

pub(super) struct NativeDrop<'a> {
    windows: &'a mut Windows,
    data: &'a Sender<super::Read>,
    waker: &'a Waker,
}

impl Backend for NativeDrop<'_> {
    fn answer(&mut self, offer: OfferId, operation: DropOperation, mime: Option<&str>) {
        if let Some(found) = self.windows.shared.borrow_mut().offers.get_mut(&offer) {
            found.effect = effect(operation);
            found.mime = mime.map(Arc::from);
        }
    }

    fn read(&mut self, offer: OfferId, index: u32, mime: &str) -> Result<(), DndError> {
        let shared = self.windows.shared.borrow();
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
        // OLE took the answer at the drop; only the data read for it is left.
        let mut shared = self.windows.shared.borrow_mut();
        shared.offers.remove(&offer);
        shared.current.take_if(|(current, ..)| *current == offer);
    }

    fn start_drag(&mut self, source: &Source) -> Result<(), DndError> {
        let failed = |error: windows::core::Error| {
            DndError::with_description(ErrorCode::Io, error.message().clone())
        };
        // SAFETY: the shell's data object, which takes any format through `SetData`.
        let data: IDataObject = unsafe { SHCreateDataObject(None, None, None) }.map_err(failed)?;
        let mut offered = false;
        for (index, mime) in source.mimes.iter().enumerate() {
            // Windows asks for data inside its modal loop, where the app cannot answer: only
            // what was sent ahead is offered.
            let Some(bytes) = source.sent(index) else {
                continue;
            };
            if let Some(format) = registered(mime) {
                offered |= set_stream(&data, format, bytes);
            }
            if &**mime == URI_LIST
                && let Some(files) = drop_files(bytes)
            {
                offered |= set(&data, CF_HDROP.0, &files);
            }
            if PLAIN_TEXT.contains(&&**mime)
                && let Ok(text) = std::str::from_utf8(bytes)
            {
                let wide: Vec<u8> = text
                    .encode_utf16()
                    .chain([0])
                    .flat_map(u16::to_le_bytes)
                    .collect();
                offered |= set(&data, CF_UNICODETEXT.0, &wide);
            }
        }
        if !offered {
            return Err(DndError::with_description(
                ErrorCode::NotFound,
                "Windows drags carry only data sent ahead",
            ));
        }
        if let Some(image) = source.image(0).and_then(drag_image)
            && let Ok(helper) =
                // SAFETY: OLE is initialized on this thread.
                unsafe {
                    CoCreateInstance::<_, IDragSourceHelper>(
                        &CLSID_DragDropHelper,
                        None,
                        CLSCTX_INPROC_SERVER,
                    )
                }
        {
            // SAFETY: the helper takes the bitmap on success.
            if unsafe { helper.InitializeFromBitmap(&raw const image, &data) }.is_err() {
                // SAFETY: not taken.
                let _ = unsafe { DeleteObject(image.hbmpDragImage.into()) };
            }
        }
        let mut effects = DROPEFFECT_NONE;
        if source.operations.copy {
            effects |= DROPEFFECT_COPY;
        }
        if source.operations.move_ {
            effects |= DROPEFFECT_MOVE;
        }
        self.windows.shared.borrow_mut().pending = Some((data, effects));
        // SAFETY: our own window, on this thread.
        unsafe {
            PostMessageW(
                Some(self.windows.messages),
                START_DRAG,
                WPARAM(0),
                LPARAM(0),
            )
        }
        .map_err(failed)
    }

    fn show_image(&mut self, _: Option<&Image>) {
        // The shell's drag helper keeps the image it started with.
    }

    fn cancel_drag(&mut self) {
        let mut shared = self.windows.shared.borrow_mut();
        shared.pending = None;
        shared.cancel = shared.modal;
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::System::Ole::{CF_UNICODETEXT, OleInitialize};
    use windows::Win32::UI::Shell::SHCreateDataObject;

    use super::{Image, fit, formats, read, registered, set, set_stream};

    /// A registered type comes back from a data object as long as it went in: a global block,
    /// which a reader sizes with `GlobalSize`, may be longer than what was put in it.
    #[test]
    fn a_registered_type_keeps_its_exact_length() {
        const MIME: &str = "application/x-tui-lipan-length-test";
        // SAFETY: once on this test's thread, before any OLE call.
        unsafe { OleInitialize(None) }.expect("OLE");
        let format = registered(MIME).expect("a registered format");
        for length in [0, 1, 7, 8, 9, 15, 16, 17, 4095, 4097] {
            let bytes: Vec<u8> = (0..length)
                .map(|at| u8::try_from(at % 251 + 1).unwrap())
                .collect();
            // SAFETY: OLE is initialized on this thread.
            let data = unsafe { SHCreateDataObject(None, None, None) }.expect("a data object");
            assert!(set_stream(&data, format, &bytes));
            assert!(formats(&data).iter().any(|(mime, _)| &**mime == MIME));
            assert_eq!(read(&data, format), Ok(bytes), "{length} bytes");
        }
        // Text keeps its terminator, and reads up to it.
        // SAFETY: as above.
        let data = unsafe { SHCreateDataObject(None, None, None) }.expect("a data object");
        let wide: Vec<u8> = "pane 7"
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        assert!(set(&data, CF_UNICODETEXT.0, &wide));
        assert_eq!(read(&data, CF_UNICODETEXT.0), Ok(b"pane 7".to_vec()));
    }

    #[test]
    fn a_wide_drag_image_shrinks_to_fit_without_darkening_its_edges() {
        // Opaque red on the left half, fully transparent black on the right.
        let (width, height) = (500, 100);
        let pixels = (0..height)
            .flat_map(|_| (0..width).map(|x| if x < 251 { [255, 0, 0, 255] } else { [0; 4] }))
            .flatten()
            .collect();
        let image = Image {
            width,
            height,
            pixels,
        };
        let (width, height, pixels) = fit(&image, 256);
        assert_eq!((width, height), (256, 51));
        let row: Vec<&[u8]> = pixels.chunks_exact(4).take(256).collect();
        assert_eq!(row[0], [255, 0, 0, 255]);
        // Where red meets transparent, the color stays red and only the alpha falls.
        let edge = row[128];
        assert_eq!(&edge[..3], [255, 0, 0]);
        assert!(edge[3] < 255);
        assert_eq!(row[255][3], 0);
    }
}
