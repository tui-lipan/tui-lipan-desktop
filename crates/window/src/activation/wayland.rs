#![allow(unsafe_code)]

use std::time::Instant;

use tui_lipan::host::ActivationToken;
use wayland_client::backend::{Backend, ObjectId};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_registry, wl_surface::WlSurface};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;
use winit::event_loop::OwnedDisplayHandle;
use winit::raw_window_handle::{
    HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle,
};
use winit::window::Window;

struct ActivationQueue;

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for ActivationQueue {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

wayland_client::delegate_noop!(ActivationQueue: ignore XdgActivationV1);

pub(super) fn activate(
    window: &Window,
    display: &OwnedDisplayHandle,
    token: ActivationToken,
    deadline: Instant,
) -> Option<()> {
    let RawDisplayHandle::Wayland(display_handle) = display.display_handle().ok()?.as_raw() else {
        return None;
    };
    let RawWindowHandle::Wayland(surface_handle) = window.window_handle().ok()?.as_raw() else {
        return None;
    };
    // SAFETY: the owned display and window are retained by the worker until all guest objects have
    // been destroyed. This backend borrows the display and never disconnects it.
    let backend = unsafe { Backend::from_foreign_display(display_handle.display.as_ptr().cast()) };
    let connection = Connection::from_backend(backend);
    let (globals, queue) = registry_queue_init::<ActivationQueue>(&connection).ok()?;
    let request = (|| {
        if Instant::now() >= deadline {
            return None;
        }
        // SAFETY: the borrowed window owns this wl_surface for the duration of the request.
        let surface_id = unsafe {
            ObjectId::from_ptr(
                WlSurface::interface(),
                surface_handle.surface.as_ptr().cast(),
            )
        }
        .ok()?;
        let surface = WlSurface::from_id(&connection, surface_id).ok()?;
        let activation: XdgActivationV1 = globals.bind(&queue.handle(), 1..=1, ()).ok()?;
        activation.activate(token.into_string(), &surface);
        activation.destroy();
        Some(())
    })();
    globals.destroy();
    connection.flush().ok()?;
    request
}
