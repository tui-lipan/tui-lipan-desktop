//! Winit's Wayland connection, for objects and event queues of our own.

#![allow(unsafe_code)]

use wayland_client::backend::{Backend, ObjectId};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Proxy};
use winit::event_loop::OwnedDisplayHandle;
use winit::raw_window_handle::{
    HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle,
};
use winit::window::Window;

/// Winit's connection, and the display it borrows.
///
/// Declare it after everything that uses the connection, so the display goes last.
pub(crate) struct SharedConnection {
    connection: Connection,
    _display: OwnedDisplayHandle,
}

impl SharedConnection {
    /// `None` off Wayland.
    pub(crate) fn new(display: &OwnedDisplayHandle) -> Option<Self> {
        let RawDisplayHandle::Wayland(handle) = display.display_handle().ok()?.as_raw() else {
            return None;
        };
        // SAFETY: `_display` keeps winit's display alive for as long as this connection, which
        // borrows it and never disconnects it.
        let backend = unsafe { Backend::from_foreign_display(handle.display.as_ptr().cast()) };
        Some(Self {
            connection: Connection::from_backend(backend),
            _display: display.clone(),
        })
    }

    pub(crate) fn get(&self) -> &Connection {
        &self.connection
    }

    /// `window`'s surface, as an object of this connection.
    pub(crate) fn surface(&self, window: &Window) -> Option<WlSurface> {
        WlSurface::from_id(&self.connection, surface_id(window)?).ok()
    }
}

/// The id of `window`'s surface. `None` off Wayland.
pub(crate) fn surface_id(window: &Window) -> Option<ObjectId> {
    let RawWindowHandle::Wayland(handle) = window.window_handle().ok()?.as_raw() else {
        return None;
    };
    // SAFETY: the window owns this wl_surface while it is borrowed here.
    unsafe { ObjectId::from_ptr(WlSurface::interface(), handle.surface.as_ptr().cast()) }.ok()
}
