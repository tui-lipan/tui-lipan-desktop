//! Wayland drag and drop: `wl_data_device` on winit's connection, through a queue of our own.
//!
//! Winit 0.30 binds no data device on Wayland, so this one is the client's only one and the
//! compositor sends it every drag that crosses our surfaces. Winit reads the socket; this queue
//! is drained after each loop iteration.

#![allow(unsafe_code)]

use std::collections::HashMap;
use std::io::{Read as _, Write as _};
use std::os::fd::{AsFd as _, BorrowedFd, OwnedFd};
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::thread::JoinHandle;

use rustix::event::{EventfdFlags, PollFd, PollFlags, Timespec, eventfd, poll};

use tui_lipan::dnd::{DndError, DropOperation, DropOperations, ErrorCode};
use tui_lipan::host::HostWindowId;
use wayland_client::backend::{Backend as WaylandBackend, ObjectId};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_data_device::{self, WlDataDevice};
use wayland_client::protocol::wl_data_device_manager::{DndAction, WlDataDeviceManager};
use wayland_client::protocol::wl_data_offer::{self, WlDataOffer};
use wayland_client::protocol::wl_data_source::{self, WlDataSource};
use wayland_client::protocol::wl_pointer::{self, WlPointer};
use wayland_client::protocol::wl_region::WlRegion;
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::protocol::wl_shm::{self, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use winit::event_loop::OwnedDisplayHandle;
use winit::raw_window_handle::{
    HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle,
};
use winit::window::Window;

use super::core::{Backend, Chunk, OfferId};
use super::drag::{Image, Source, SourceReport};
use crate::host::Waker;

/// The most a single drop read keeps, as the protocol's floor for data sent ahead.
const MAX_READ: usize = 64 * 1024 * 1024;
const READ_CHUNK: usize = 64 * 1024;

/// What the data device reported, in order.
pub(super) enum Report {
    Enter {
        surface: u32,
        offer: OfferId,
        x: f64,
        y: f64,
        operations: DropOperations,
        mimes: Vec<Arc<str>>,
    },
    Motion {
        x: f64,
        y: f64,
    },
    Actions(DropOperations),
    Leave,
    Drop,
    /// About the drag out of one of our windows.
    Source(SourceReport),
}

struct Offer {
    proxy: WlDataOffer,
    id: OfferId,
    mimes: Vec<Arc<str>>,
    actions: DropOperations,
}

#[derive(Default)]
struct Queue {
    offers: HashMap<ObjectId, Offer>,
    next_offer: OfferId,
    /// The offer of the drag over one of our surfaces, and the serial of its enter.
    current: Option<(ObjectId, u32)>,
    /// The latest clipboard offer, which this device also receives and must free.
    selection: Option<WlDataOffer>,
    reports: Vec<Report>,
    /// A pointer of our own, for the serial of the press that a drag out needs.
    pointer: Option<WlPointer>,
    press_serial: Option<u32>,
    /// The drag out was dropped (`dnd_drop_performed`), whatever happens to it next.
    dropped: bool,
    /// Esc reaches the app during a drag, which then ends the drag itself, so a drag the
    /// compositor cancels without a drop was dropped where nothing took it.
    escape_reaches_app: bool,
}

/// A drag out of one of our windows, and the image beside the pointer.
struct Drag {
    source: WlDataSource,
    icon: Option<(WlSurface, i32)>,
    buffer: Option<WlBuffer>,
}

pub(super) struct Wayland {
    connection: Connection,
    queue: EventQueue<Queue>,
    state: Queue,
    manager: WlDataDeviceManager,
    device: WlDataDevice,
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    /// Each window's surface, on this connection, and the window for its scale.
    origins: HashMap<HostWindowId, (WlSurface, Arc<Window>)>,
    drag: Option<Drag>,
    /// Reads the socket while winit sleeps. Declared before `_display`, so it is stopped and
    /// joined before the display can go.
    _reader: Reader,
    /// Our display connection must outlive every proxy above.
    _display: OwnedDisplayHandle,
}

impl Wayland {
    /// Bind a data device on winit's connection, or `None` off Wayland or without one.
    pub(super) fn new(display: &OwnedDisplayHandle, waker: &Waker) -> Option<Self> {
        let RawDisplayHandle::Wayland(handle) = display.display_handle().ok()?.as_raw() else {
            return None;
        };
        // SAFETY: `_display` keeps winit's display alive for as long as this connection, which
        // borrows it and never disconnects it.
        let backend =
            unsafe { WaylandBackend::from_foreign_display(handle.display.as_ptr().cast()) };
        let connection = Connection::from_backend(backend);
        let (globals, mut queue) = registry_queue_init::<Queue>(&connection).ok()?;
        // Hyprland leaves keys to the focused window during a drag. Mutter and KWin take Esc and
        // cancel the drag, which a drop on nothing also does.
        let escape_reaches_app = globals.contents().with_list(|list| {
            list.iter()
                .any(|global| global.interface.starts_with("hyprland_"))
        });
        let handle = queue.handle();
        let manager: WlDataDeviceManager = globals.bind(&handle, 3..=3, ()).ok()?;
        let seat: WlSeat = globals.bind(&handle, 1..=5, ()).ok()?;
        let compositor: Option<WlCompositor> = globals.bind(&handle, 4..=4, ()).ok();
        let shm: Option<WlShm> = globals.bind(&handle, 1..=1, ()).ok();
        let device = manager.get_data_device(&seat, &handle, ());
        let mut state = Queue {
            escape_reaches_app,
            ..Queue::default()
        };
        queue.roundtrip(&mut state).ok()?;
        let reader = Reader::spawn(connection.clone(), waker.clone())?;
        Some(Self {
            connection,
            queue,
            state,
            manager,
            device,
            compositor,
            shm,
            origins: HashMap::new(),
            drag: None,
            _reader: reader,
            _display: display.clone(),
        })
    }

    /// Let drags start from `window`'s surface.
    pub(super) fn open(&mut self, id: HostWindowId, window: &Arc<Window>) {
        let Some(surface) = surface_object(window)
            .and_then(|object| WlSurface::from_id(&self.connection, object).ok())
        else {
            return;
        };
        self.origins.insert(id, (surface, Arc::clone(window)));
    }

    /// Forget a closed window's surface.
    pub(super) fn close(&mut self, id: HostWindowId) {
        self.origins.remove(&id);
    }

    /// The protocol id of `window`'s surface, which drag events name.
    pub(super) fn surface_id(window: &Window) -> Option<u32> {
        surface_object(window).map(|id| id.protocol_id())
    }

    /// Handle what arrived since the last call.
    pub(super) fn dispatch(&mut self) -> Vec<Report> {
        // A broken connection breaks winit's too, which reports it.
        let _ = self.queue.dispatch_pending(&mut self.state);
        std::mem::take(&mut self.state.reports)
    }

    /// The native side of a drop, reading on worker threads that send to `data` and wake `waker`.
    pub(super) fn backend<'a>(
        &'a mut self,
        data: &'a Sender<super::Read>,
        waker: &'a Waker,
    ) -> NativeDrop<'a> {
        NativeDrop {
            wayland: self,
            data,
            waker,
        }
    }

    fn offer(&self, id: OfferId) -> Option<&Offer> {
        self.state.offers.values().find(|offer| offer.id == id)
    }

    /// A shared-memory buffer holding `image` at `scale`, padded to a whole number of its pixels.
    fn buffer(&self, image: &Image, scale: u32) -> Option<WlBuffer> {
        let shm = self.shm.as_ref()?;
        let width = image.width.div_ceil(scale) * scale;
        let height = image.height.div_ceil(scale) * scale;
        let stride = width.checked_mul(4)?;
        let size = i32::try_from(stride.checked_mul(height)?).ok()?;
        let mut bytes = vec![0; usize::try_from(size).ok()?];
        for (row, pixels) in image
            .pixels
            .chunks_exact(image.width as usize * 4)
            .enumerate()
        {
            let start = row * stride as usize;
            for (at, rgba) in pixels.chunks_exact(4).enumerate() {
                bytes[start + at * 4..start + at * 4 + 4]
                    .copy_from_slice(&premultiplied_bgra(rgba));
            }
        }
        let fd = rustix::fs::memfd_create("tui-lipan-drag-image", rustix::fs::MemfdFlags::CLOEXEC)
            .ok()?;
        let mut file = std::fs::File::from(fd);
        file.write_all(&bytes).ok()?;
        let handle = self.queue.handle();
        let pool = shm.create_pool(file.as_fd(), size, &handle, ());
        let buffer = pool.create_buffer(
            0,
            i32::try_from(width).ok()?,
            i32::try_from(height).ok()?,
            i32::try_from(stride).ok()?,
            wl_shm::Format::Argb8888,
            &handle,
            (),
        );
        pool.destroy();
        Some(buffer)
    }

    /// Put `image` on the drag icon, or clear it.
    fn show(&self, icon: &WlSurface, scale: i32, image: Option<&Image>) -> Option<WlBuffer> {
        let buffer = image.and_then(|image| self.buffer(image, scale.unsigned_abs()));
        icon.set_buffer_scale(scale);
        icon.attach(buffer.as_ref(), 0, 0);
        if let Some(image) = image {
            icon.damage_buffer(
                0,
                0,
                i32::try_from(image.width).unwrap_or(i32::MAX),
                i32::try_from(image.height).unwrap_or(i32::MAX),
            );
        }
        icon.commit();
        buffer
    }

    fn end_drag(&mut self) {
        if let Some(drag) = self.drag.take() {
            drag.source.destroy();
            if let Some((icon, _)) = drag.icon {
                icon.destroy();
            }
            if let Some(buffer) = drag.buffer {
                buffer.destroy();
            }
            let _ = self.connection.flush();
        }
    }
}

/// Reads the socket for our queue and wakes the loop when something arrives for it.
///
/// Winit reads the socket too, but only wakes for its own events: while another app has the
/// pointer, a drop target's request for our data would wait until something else woke the loop,
/// and give up first. Readers share the socket through libwayland's prepare-and-read protocol.
///
/// Dropping it stops and joins the thread: the connection borrows winit's display, which must not
/// be touched once it goes.
struct Reader {
    stop: Arc<OwnedFd>,
    thread: Option<JoinHandle<()>>,
}

impl Reader {
    fn spawn(connection: Connection, waker: Waker) -> Option<Self> {
        let stop = Arc::new(eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK).ok()?);
        let signal = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("wayland-dnd-read".into())
            .spawn(move || read(&connection, &waker, &signal))
            .ok()?;
        Some(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        let _ = rustix::io::write(&*self.stop, &1_u64.to_ne_bytes());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Read the socket until `stop` is signalled or the connection breaks.
fn read(connection: &Connection, waker: &Waker, stop: &OwnedFd) {
    // Bounded, so that a reader waiting on us is never held for long.
    const HOLD: Timespec = Timespec {
        tv_sec: 0,
        tv_nsec: 100_000_000,
    };
    const BACKOFF: Timespec = Timespec {
        tv_sec: 0,
        tv_nsec: 2_000_000,
    };
    // Whether `stop` was signalled while waiting up to `timeout` for `fd`, and whether `fd` is
    // readable.
    let wait = |fd: Option<BorrowedFd<'_>>, timeout: &Timespec| {
        let mut fds = vec![PollFd::new(stop, PollFlags::IN)];
        if let Some(fd) = &fd {
            fds.push(PollFd::new(fd, PollFlags::IN));
        }
        if poll(&mut fds, Some(timeout)).is_err() {
            return (false, false);
        }
        let stopped = !fds[0].revents().is_empty();
        let ready = fds.get(1).is_some_and(|fd| !fd.revents().is_empty());
        (stopped, ready)
    };
    loop {
        let Some(guard) = connection.prepare_read() else {
            // Events already wait in our queue: hand them to the loop.
            if connection.backend().dispatch_inner_queue().is_err() {
                return;
            }
            let _ = waker.wake();
            if wait(None, &BACKOFF).0 {
                return;
            }
            continue;
        };
        let (stopped, ready) = wait(Some(guard.connection_fd()), &HOLD);
        if stopped {
            // Dropping the guard cancels the read.
            return;
        }
        if !ready {
            continue;
        }
        match guard.read() {
            Ok(0) => {}
            Ok(_) => {
                let _ = waker.wake();
            }
            Err(wayland_client::backend::WaylandError::Io(error))
                if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(_) => return,
        }
    }
}

/// `window`'s surface, as an object of winit's connection.
fn surface_object(window: &Window) -> Option<ObjectId> {
    let RawWindowHandle::Wayland(handle) = window.window_handle().ok()?.as_raw() else {
        return None;
    };
    // SAFETY: the window owns this wl_surface while it is borrowed here.
    unsafe { ObjectId::from_ptr(WlSurface::interface(), handle.surface.as_ptr().cast()) }.ok()
}

/// One straight-alpha RGBA pixel as Wayland's premultiplied little-endian ARGB.
fn premultiplied_bgra(rgba: &[u8]) -> [u8; 4] {
    let alpha = u16::from(rgba[3]);
    let scale = |channel: u8| u8::try_from((u16::from(channel) * alpha + 127) / 255).unwrap_or(255);
    [scale(rgba[2]), scale(rgba[1]), scale(rgba[0]), rgba[3]]
}

pub(super) struct NativeDrop<'a> {
    wayland: &'a mut Wayland,
    data: &'a Sender<super::Read>,
    waker: &'a Waker,
}

impl Backend for NativeDrop<'_> {
    fn answer(&mut self, offer: OfferId, operation: DropOperation, mime: Option<&str>) {
        let Some(found) = self.wayland.offer(offer) else {
            return;
        };
        let serial = self
            .wayland
            .state
            .current
            .as_ref()
            .filter(|(id, _)| *id == found.proxy.id())
            .map(|(_, serial)| *serial);
        if let Some(serial) = serial {
            found.proxy.accept(serial, mime.map(str::to_owned));
        }
        let action = action(operation);
        found.proxy.set_actions(action, action);
        let _ = self.wayland.connection.flush();
    }

    fn read(&mut self, offer: OfferId, index: u32, mime: &str) -> Result<(), DndError> {
        let found = self
            .wayland
            .offer(offer)
            .ok_or_else(|| DndError::new(ErrorCode::Invalid))?;
        let (mut reader, writer) = std::io::pipe()
            .map_err(|error| DndError::with_description(ErrorCode::Io, error.to_string()))?;
        found
            .proxy
            .receive(mime.to_owned(), std::os::fd::AsFd::as_fd(&writer));
        let _ = self.wayland.connection.flush();
        // The source writes into its own copy of the pipe; ours must close for reads to end.
        drop(writer);
        let (data, waker) = (self.data.clone(), self.waker.clone());
        std::thread::Builder::new()
            .name("drop-read".into())
            .spawn(move || {
                let mut total = 0;
                let mut buffer = vec![0; READ_CHUNK];
                loop {
                    let chunk = match reader.read(&mut buffer) {
                        Ok(0) => Chunk::End,
                        Ok(read) if total + read > MAX_READ => {
                            Chunk::Failed(DndError::new(ErrorCode::TooBig))
                        }
                        Ok(read) => {
                            total += read;
                            Chunk::Bytes(buffer[..read].to_vec())
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(error) => Chunk::Failed(DndError::with_description(
                            ErrorCode::Io,
                            error.to_string(),
                        )),
                    };
                    let last = !matches!(chunk, Chunk::Bytes(_));
                    if data.send((offer, index, chunk)).is_err() {
                        return;
                    }
                    waker.wake();
                    if last {
                        return;
                    }
                }
            })
            .map(|_| ())
            .map_err(|error| DndError::with_description(ErrorCode::Io, error.to_string()))
    }

    fn finish(&mut self, offer: OfferId, operation: DropOperation, dropped: bool) {
        let state = &mut self.wayland.state;
        let key = state
            .offers
            .iter()
            .find(|(_, found)| found.id == offer)
            .map(|(key, _)| key.clone());
        let Some((key, found)) = key.and_then(|key| state.offers.remove_entry(&key)) else {
            return;
        };
        if state.current.as_ref().is_some_and(|(id, _)| *id == key) {
            state.current = None;
        }
        if dropped && operation != DropOperation::None {
            let action = action(operation);
            found.proxy.set_actions(action, action);
            found.proxy.finish();
        }
        found.proxy.destroy();
        let _ = self.wayland.connection.flush();
    }

    fn start_drag(&mut self, source: &Source) -> Result<(), DndError> {
        let (window, mimes, operations) = (source.window, &source.mimes, source.operations);
        let image = source.image(0);
        let wayland = &mut *self.wayland;
        wayland.end_drag();
        let (origin, handle) = wayland
            .origins
            .get(&window)
            .ok_or_else(|| DndError::new(ErrorCode::Invalid))?;
        let queue = wayland.queue.handle();
        let source = wayland.manager.create_data_source(&queue, ());
        wayland.state.dropped = false;
        for mime in mimes {
            source.offer(mime.to_string());
        }
        let mut actions = DndAction::empty();
        if operations.copy {
            actions |= DndAction::Copy;
        }
        if operations.move_ {
            actions |= DndAction::Move;
        }
        source.set_actions(actions);
        #[allow(clippy::cast_possible_truncation)]
        let scale = handle.scale_factor().round().clamp(1.0, 8.0) as i32;
        let icon = image.and(wayland.compositor.as_ref()).map(|compositor| {
            let icon = compositor.create_surface(&queue, ());
            // The image must not take the pointer: the compositor would find it under the
            // pointer and take it for the drop target.
            let region = compositor.create_region(&queue, ());
            icon.set_input_region(Some(&region));
            region.destroy();
            icon
        });
        let buffer = icon
            .as_ref()
            .and_then(|icon| wayland.show(icon, scale, image));
        // Compositors that check it want the press holding the pointer; without one seen, 0.
        let serial = wayland.state.press_serial.unwrap_or(0);
        wayland
            .device
            .start_drag(Some(&source), origin, icon.as_ref(), serial);
        let _ = wayland.connection.flush();
        wayland.drag = Some(Drag {
            source,
            icon: icon.map(|icon| (icon, scale)),
            buffer,
        });
        Ok(())
    }

    fn show_image(&mut self, image: Option<&Image>) {
        let wayland = &mut *self.wayland;
        let Some((icon, scale)) = wayland.drag.as_ref().and_then(|drag| drag.icon.clone()) else {
            return;
        };
        let buffer = wayland.show(&icon, scale, image);
        if let Some(drag) = wayland.drag.as_mut()
            && let Some(old) = std::mem::replace(&mut drag.buffer, buffer)
        {
            old.destroy();
        }
        let _ = wayland.connection.flush();
    }

    fn cancel_drag(&mut self) {
        self.wayland.end_drag();
    }
}

fn action(operation: DropOperation) -> DndAction {
    match operation {
        DropOperation::Copy => DndAction::Copy,
        DropOperation::Move => DndAction::Move,
        DropOperation::None => DndAction::empty(),
    }
}

fn operations(actions: WEnum<DndAction>) -> DropOperations {
    let actions = match actions {
        WEnum::Value(actions) => actions,
        WEnum::Unknown(bits) => DndAction::from_bits_truncate(bits),
    };
    DropOperations {
        copy: actions.contains(DndAction::Copy),
        move_: actions.contains(DndAction::Move),
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for Queue {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

wayland_client::delegate_noop!(Queue: ignore WlDataDeviceManager);
wayland_client::delegate_noop!(Queue: WlCompositor);
wayland_client::delegate_noop!(Queue: ignore WlShm);
wayland_client::delegate_noop!(Queue: WlShmPool);
wayland_client::delegate_noop!(Queue: WlRegion);
wayland_client::delegate_noop!(Queue: ignore WlBuffer);
wayland_client::delegate_noop!(Queue: ignore WlSurface);

impl Dispatch<WlSeat, ()> for Queue {
    fn event(
        state: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        (): &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
        else {
            return;
        };
        let has_pointer = capabilities.contains(wl_seat::Capability::Pointer);
        if has_pointer && state.pointer.is_none() {
            state.pointer = Some(seat.get_pointer(queue, ()));
        } else if !has_pointer && let Some(pointer) = state.pointer.take() {
            if pointer.version() >= 3 {
                pointer.release();
            }
            state.press_serial = None;
        }
    }
}

impl Dispatch<WlPointer, ()> for Queue {
    fn event(
        state: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_pointer::Event::Button {
            serial,
            state: WEnum::Value(wl_pointer::ButtonState::Pressed),
            ..
        } = event
        {
            state.press_serial = Some(serial);
        }
    }
}

impl Dispatch<WlDataSource, ()> for Queue {
    fn event(
        state: &mut Self,
        _: &WlDataSource,
        event: wl_data_source::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let report = match event {
            wl_data_source::Event::Target { mime_type } => SourceReport::Accepted(mime_type),
            wl_data_source::Event::Send { mime_type, fd } => SourceReport::Send {
                mime: mime_type,
                sink: Box::new(std::fs::File::from(fd)),
            },
            wl_data_source::Event::Cancelled => cancelled(state.dropped, state.escape_reaches_app),
            wl_data_source::Event::DndDropPerformed => {
                state.dropped = true;
                SourceReport::Dropped
            }
            wl_data_source::Event::DndFinished => SourceReport::Finished,
            wl_data_source::Event::Action { dnd_action } => {
                let operations = operations(dnd_action);
                SourceReport::Action(if operations.move_ {
                    DropOperation::Move
                } else if operations.copy {
                    DropOperation::Copy
                } else {
                    DropOperation::None
                })
            }
            _ => return,
        };
        state.reports.push(Report::Source(report));
    }
}

/// What a drag the compositor cancelled ended with. A compositor cancels both a drag dropped
/// where nothing took it and, if it takes Esc itself (GNOME, KDE), one the user ended with Esc.
/// Only a drop it reported, or a compositor that leaves Esc to the app, tells that the user
/// dropped; otherwise the drag counts as canceled, which keeps what was dragged in place.
fn cancelled(dropped: bool, escape_reaches_app: bool) -> SourceReport {
    if dropped || escape_reaches_app {
        SourceReport::Refused
    } else {
        SourceReport::Cancelled
    }
}

impl Dispatch<WlDataOffer, ()> for Queue {
    fn event(
        state: &mut Self,
        proxy: &WlDataOffer,
        event: wl_data_offer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(offer) = state.offers.get_mut(&proxy.id()) else {
            return;
        };
        match event {
            wl_data_offer::Event::Offer { mime_type } => offer.mimes.push(mime_type.into()),
            wl_data_offer::Event::SourceActions { source_actions } => {
                offer.actions = operations(source_actions);
                if state
                    .current
                    .as_ref()
                    .is_some_and(|(id, _)| *id == proxy.id())
                {
                    state.reports.push(Report::Actions(offer.actions));
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlDataDevice, ()> for Queue {
    fn event(
        state: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::DataOffer { id } => {
                state.next_offer += 1;
                state.offers.insert(
                    id.id(),
                    Offer {
                        proxy: id,
                        id: state.next_offer,
                        mimes: Vec::new(),
                        actions: DropOperations::default(),
                    },
                );
            }
            wl_data_device::Event::Enter {
                serial,
                surface,
                x,
                y,
                id,
            } => {
                let Some(offer) = id.and_then(|id| state.offers.get(&id.id())) else {
                    return;
                };
                state.current = Some((offer.proxy.id(), serial));
                state.reports.push(Report::Enter {
                    surface: surface.id().protocol_id(),
                    offer: offer.id,
                    x,
                    y,
                    operations: offer.actions,
                    mimes: offer.mimes.clone(),
                });
            }
            wl_data_device::Event::Motion { x, y, .. } => {
                if state.current.is_some() {
                    state.reports.push(Report::Motion { x, y });
                }
            }
            wl_data_device::Event::Leave => {
                if state.current.is_some() {
                    state.reports.push(Report::Leave);
                }
            }
            wl_data_device::Event::Drop => {
                if state.current.is_some() {
                    state.reports.push(Report::Drop);
                }
            }
            wl_data_device::Event::Selection { id } => {
                if let Some(previous) = state.selection.take() {
                    state.offers.remove(&previous.id());
                    previous.destroy();
                }
                state.selection = id;
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(Queue, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ()),
    ]);
}

#[cfg(test)]
mod tests {
    use super::{SourceReport, cancelled};

    /// A cancel the compositor sends is a drop on nothing only with evidence of a drop: one it
    /// reported, or Esc that would have reached the app instead. Otherwise it may be Esc.
    #[test]
    fn a_cancel_is_a_drop_on_nothing_only_with_evidence() {
        assert!(matches!(cancelled(true, false), SourceReport::Refused));
        assert!(matches!(cancelled(false, true), SourceReport::Refused));
        assert!(matches!(cancelled(false, false), SourceReport::Cancelled));
    }
}
