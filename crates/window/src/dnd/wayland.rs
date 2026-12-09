//! Wayland drag and drop: `wl_data_device` on winit's connection, through a queue of our own.
//!
//! Winit 0.30 binds no data device on Wayland, so this one is the client's only one and the
//! compositor sends it every drag that crosses our surfaces. Winit reads the socket; this queue
//! is drained after each loop iteration.

#![allow(unsafe_code)]

use std::collections::HashMap;
use std::io::Read as _;
use std::sync::Arc;
use std::sync::mpsc::Sender;

use tui_lipan::dnd::{DndError, DropOperation, DropOperations, ErrorCode};
use wayland_client::backend::{Backend as WaylandBackend, ObjectId};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_data_device::{self, WlDataDevice};
use wayland_client::protocol::wl_data_device_manager::{DndAction, WlDataDeviceManager};
use wayland_client::protocol::wl_data_offer::{self, WlDataOffer};
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use winit::event_loop::OwnedDisplayHandle;
use winit::raw_window_handle::{
    HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle,
};
use winit::window::Window;

use super::core::{Backend, Chunk, OfferId};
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
}

pub(super) struct Wayland {
    connection: Connection,
    queue: EventQueue<Queue>,
    state: Queue,
    /// Our display connection must outlive every proxy above.
    _display: OwnedDisplayHandle,
    _device: WlDataDevice,
}

impl Wayland {
    /// Bind a data device on winit's connection, or `None` off Wayland or without one.
    pub(super) fn new(display: &OwnedDisplayHandle) -> Option<Self> {
        let RawDisplayHandle::Wayland(handle) = display.display_handle().ok()?.as_raw() else {
            return None;
        };
        // SAFETY: `_display` keeps winit's display alive for as long as this connection, which
        // borrows it and never disconnects it.
        let backend =
            unsafe { WaylandBackend::from_foreign_display(handle.display.as_ptr().cast()) };
        let connection = Connection::from_backend(backend);
        let (globals, mut queue) = registry_queue_init::<Queue>(&connection).ok()?;
        let handle = queue.handle();
        let manager: WlDataDeviceManager = globals.bind(&handle, 3..=3, ()).ok()?;
        let seat: WlSeat = globals.bind(&handle, 1..=1, ()).ok()?;
        let device = manager.get_data_device(&seat, &handle, ());
        let mut state = Queue::default();
        queue.roundtrip(&mut state).ok()?;
        Some(Self {
            connection,
            queue,
            state,
            _display: display.clone(),
            _device: device,
        })
    }

    /// The protocol id of `window`'s surface, which drag events name.
    pub(super) fn surface_id(window: &Window) -> Option<u32> {
        let RawWindowHandle::Wayland(handle) = window.window_handle().ok()?.as_raw() else {
            return None;
        };
        // SAFETY: the window owns this wl_surface while it is borrowed here.
        let id =
            unsafe { ObjectId::from_ptr(WlSurface::interface(), handle.surface.as_ptr().cast()) };
        id.ok().map(|id| id.protocol_id())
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

wayland_client::delegate_noop!(Queue: ignore WlSeat);
wayland_client::delegate_noop!(Queue: ignore WlDataDeviceManager);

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
