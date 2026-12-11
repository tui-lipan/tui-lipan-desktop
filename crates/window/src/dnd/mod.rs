//! Native drag and drop, as the terminal side of tui-lipan's drag-and-drop protocol.
//!
//! One service serves every window of the process: a drag spans windows, and on Wayland one data
//! device receives the drags for all of a client's surfaces. See `dev/design/drag-and-drop.md`.

mod core;
mod drag;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(all(unix, not(target_os = "macos")))]
mod wayland;
#[cfg(windows)]
mod win32;

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use tui_lipan::dnd::TaggedCommand;
use tui_lipan::host::HostWindowId;
use winit::event_loop::OwnedDisplayHandle;
use winit::window::Window;

pub use self::core::DndInput;
pub(crate) use self::core::PointerReport;
use self::core::{Chunk, Core, OfferId};
use crate::host::Waker;
use crate::input::Pointer;

#[cfg(all(unix, not(target_os = "macos")))]
type Native = wayland::Wayland;
#[cfg(windows)]
type Native = win32::Windows;
#[cfg(target_os = "macos")]
type Native = macos::Mac;

/// What a platform whose callbacks name the window itself reported, in order. Positions are in
/// physical pixels within the window.
#[cfg(any(windows, target_os = "macos"))]
pub(super) enum Report {
    Enter {
        window: HostWindowId,
        offer: OfferId,
        position: Pointer,
        operations: tui_lipan::dnd::DropOperations,
        mimes: Vec<Arc<str>>,
    },
    Motion {
        position: Pointer,
        operations: tui_lipan::dnd::DropOperations,
    },
    Leave,
    Drop,
    /// About the drag out of one of our windows.
    Source(drag::SourceReport),
}

/// Data read for a drop: the offer, the one-based index of its type, and the chunk.
type Read = (OfferId, u32, Chunk);

struct Service {
    core: Core,
    native: Native,
    /// Windows by the protocol id of their surface, with the window to read its scale from.
    surfaces: HashMap<u32, (HostWindowId, Arc<Window>)>,
    /// The scale of the window the current drag is over: Wayland reports logical positions.
    #[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
    scale: f64,
    data: (Sender<Read>, Receiver<Read>),
    waker: Waker,
}

/// Drag and drop for every window, where the platform has a native backend.
pub(crate) struct DragAndDrop {
    service: RefCell<Option<Service>>,
}

impl DragAndDrop {
    /// A service that does nothing until [`Self::start`].
    pub(crate) fn new() -> Self {
        Self {
            service: RefCell::new(None),
        }
    }

    /// Start the native backend once, with the first window. Without one, nothing is supported.
    #[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(unused_variables))]
    pub(crate) fn start(&self, display: &OwnedDisplayHandle, waker: Waker) {
        if self.service.borrow().is_some() {
            return;
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        let service = Native::new(display, &waker).map(|native| Service {
            core: Core::default(),
            native,
            surfaces: HashMap::new(),
            scale: 1.0,
            data: channel(),
            waker,
        });
        #[cfg(any(windows, target_os = "macos"))]
        let service = Native::new(&waker).map(|native| Service {
            core: Core::default(),
            native,
            surfaces: HashMap::new(),
            scale: 1.0,
            data: channel(),
            waker,
        });
        *self.service.borrow_mut() = service;
    }

    /// Whether windows can take part in the protocol.
    pub(crate) fn supported(&self) -> bool {
        self.service.borrow().is_some()
    }

    /// Route drags over `window` to `id`.
    pub(crate) fn open(&self, id: HostWindowId, window: &Arc<Window>) {
        let mut service = self.service.borrow_mut();
        let Some(service) = service.as_mut() else {
            return;
        };
        #[cfg(all(unix, not(target_os = "macos")))]
        if let Some(surface) = Native::surface_id(window) {
            service.surfaces.insert(surface, (id, Arc::clone(window)));
            service.native.open(id, window);
        }
        #[cfg(any(windows, target_os = "macos"))]
        service.native.open(id, window);
    }

    /// Whether a native drag runs a modal loop of its own, inside which the host must run its
    /// loop passes from wake-ups.
    #[cfg_attr(not(windows), allow(clippy::unused_self))]
    pub(crate) fn modal(&self) -> bool {
        #[cfg(windows)]
        if let Some(service) = self.service.borrow().as_ref() {
            return service.native.modal();
        }
        false
    }

    /// The pointer moved in window `id`, or its primary button went down or up.
    pub(crate) fn pointer(&self, id: HostWindowId, report: PointerReport) {
        if let Some(service) = self.service.borrow_mut().as_mut() {
            service.core.pointer(id, report);
        }
    }

    /// The user pressed Esc in a window: a drag out under way ends as canceled. Whether there was
    /// one, so the key goes no further.
    pub(crate) fn escape(&self) -> bool {
        let mut service = self.service.borrow_mut();
        let Some(service) = service.as_mut() else {
            return false;
        };
        let Service {
            core,
            native,
            data,
            waker,
            ..
        } = service;
        let ended = core.escape(&mut native.backend(&data.0, waker));
        if ended {
            waker.wake();
        }
        ended
    }

    /// Forget a closed window.
    pub(crate) fn close(&self, id: HostWindowId) {
        let mut service = self.service.borrow_mut();
        let Some(service) = service.as_mut() else {
            return;
        };
        service.surfaces.retain(|_, (window, _)| *window != id);
        {
            let Service {
                core,
                native,
                data,
                waker,
                ..
            } = service;
            core.close(id, &mut native.backend(&data.0, waker));
            native.close(id);
        }
    }

    /// The app in window `id` sent `command`.
    pub(crate) fn command(&self, id: HostWindowId, command: TaggedCommand) {
        let mut service = self.service.borrow_mut();
        let Some(service) = service.as_mut() else {
            return;
        };
        {
            let Service {
                core,
                native,
                data,
                waker,
                ..
            } = service;
            if core.command(id, command, &mut native.backend(&data.0, waker)) {
                let _ = waker.wake();
            }
        }
    }

    /// What windows heard since the last call: native reports and data read for drops.
    pub(crate) fn drain(&self) -> Vec<(HostWindowId, DndInput)> {
        let mut service = self.service.borrow_mut();
        let Some(service) = service.as_mut() else {
            return Vec::new();
        };
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let reports = service.native.dispatch();
            let Service {
                core,
                native,
                surfaces,
                scale,
                data,
                waker,
            } = service;
            let mut backend = native.backend(&data.0, waker);
            for report in reports {
                match report {
                    wayland::Report::Enter {
                        surface,
                        offer,
                        x,
                        y,
                        operations,
                        mimes,
                    } => {
                        let Some((window, handle)) = surfaces.get(&surface) else {
                            // Not one of our windows' surfaces: refuse it.
                            backend_refuse(&mut backend, offer);
                            continue;
                        };
                        *scale = handle.scale_factor();
                        let position = Pointer {
                            x: x * *scale,
                            y: y * *scale,
                        };
                        core.enter(*window, offer, position, operations, mimes, &mut backend);
                    }
                    wayland::Report::Motion { x, y } => {
                        let position = Pointer {
                            x: x * *scale,
                            y: y * *scale,
                        };
                        core.motion(position, None);
                    }
                    wayland::Report::Actions(operations) => {
                        core.actions(operations);
                    }
                    wayland::Report::Leave => core.leave(&mut backend),
                    wayland::Report::Drop => core.drop(&mut backend),
                    wayland::Report::Source(report) => core.source_report(report, &mut backend),
                }
            }
            while let Ok((offer, index, chunk)) = data.1.try_recv() {
                core.data(offer, index, chunk, &mut backend);
            }
        }
        #[cfg(any(windows, target_os = "macos"))]
        {
            let reports = service.native.dispatch();
            let Service {
                core,
                native,
                data,
                waker,
                ..
            } = service;
            let mut backend = native.backend(&data.0, waker);
            for report in reports {
                match report {
                    Report::Enter {
                        window,
                        offer,
                        position,
                        operations,
                        mimes,
                    } => core.enter(window, offer, position, operations, mimes, &mut backend),
                    Report::Motion {
                        position,
                        operations,
                    } => core.motion(position, Some(operations)),
                    Report::Leave => core.leave(&mut backend),
                    Report::Drop => core.drop(&mut backend),
                    Report::Source(report) => core.source_report(report, &mut backend),
                }
            }
            while let Ok((offer, index, chunk)) = data.1.try_recv() {
                core.data(offer, index, chunk, &mut backend);
            }
        }
        service.core.take()
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn backend_refuse(backend: &mut dyn core::Backend, offer: OfferId) {
    backend.answer(offer, tui_lipan::dnd::DropOperation::None, None);
}
