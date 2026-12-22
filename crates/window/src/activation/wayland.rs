use std::time::Instant;

use tui_lipan::host::ActivationToken;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_registry;
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;
use winit::event_loop::OwnedDisplayHandle;
use winit::window::Window;

use crate::wayland::SharedConnection;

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
    let shared = SharedConnection::new(display)?;
    let (globals, queue) = registry_queue_init::<ActivationQueue>(shared.get()).ok()?;
    let request = (|| {
        if Instant::now() >= deadline {
            return None;
        }
        let surface = shared.surface(window)?;
        let activation: XdgActivationV1 = globals.bind(&queue.handle(), 1..=1, ()).ok()?;
        activation.activate(token.into_string(), &surface);
        activation.destroy();
        Some(())
    })();
    globals.destroy();
    shared.get().flush().ok()?;
    request
}
