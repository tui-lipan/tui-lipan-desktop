//! `wp_presentation` on winit's connection, through a queue of our own.
//!
//! Winit and the drag-and-drop reader read the socket, so this only dispatches what they queued:
//! another reader would delay input, which is what the feedback is there to measure.

use std::time::{Duration, Instant};

use rustix::time::{ClockId, clock_gettime};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum};
use wayland_protocols::wp::presentation_time::client::wp_presentation::{self, WpPresentation};
use wayland_protocols::wp::presentation_time::client::wp_presentation_feedback::{
    self, WpPresentationFeedback,
};
use winit::event_loop::OwnedDisplayHandle;
use winit::window::Window;

use super::{ShownEvidence, ShownFrame};
use crate::wayland::SharedConnection;

#[derive(Default)]
struct Reports {
    /// The clock of every reported time.
    clock: Option<ClockId>,
    shown: Vec<ShownFrame>,
}

pub(super) struct Feedback {
    queue: EventQueue<Reports>,
    reports: Reports,
    presentation: WpPresentation,
    surface: WlSurface,
    /// Keeps the display for the objects above.
    _shared: SharedConnection,
}

impl Drop for Feedback {
    fn drop(&mut self) {
        // Release the global even if some feedback has yet to arrive. The guest
        // backend retires its remaining proxies before destroying its private
        // queue. The display stays alive through SharedConnection.
        self.presentation.destroy();
    }
}

impl Feedback {
    /// `None` off Wayland, or when the compositor reports nothing we can place on our clock.
    pub(super) fn new(display: &OwnedDisplayHandle, window: &Window) -> Option<Self> {
        let shared = SharedConnection::new(display)?;
        let surface = shared.surface(window)?;
        let (globals, mut queue) = registry_queue_init::<Reports>(shared.get()).ok()?;
        let presentation = globals.bind(&queue.handle(), 1..=1, ()).ok()?;
        let mut reports = Reports::default();
        queue.roundtrip(&mut reports).ok()?;
        reports.clock?;
        Some(Self {
            queue,
            reports,
            presentation,
            surface,
            _shared: shared,
        })
    }

    pub(super) fn request(&self, frame: u64) {
        self.presentation
            .feedback(&self.surface, &self.queue.handle(), frame);
    }

    pub(super) fn poll(&mut self) -> Vec<ShownFrame> {
        // A broken connection breaks winit's too, which reports it.
        let _ = self.queue.dispatch_pending(&mut self.reports);
        std::mem::take(&mut self.reports.shown)
    }
}

/// `time` on `clock` as an [`Instant`], by how far it is from now on both.
fn instant(clock: ClockId, time: Duration) -> Option<Instant> {
    let now = clock_gettime(clock);
    let here = Instant::now();
    let now = Duration::new(
        u64::try_from(now.tv_sec).ok()?,
        u32::try_from(now.tv_nsec).ok()?,
    );
    match now.checked_sub(time) {
        Some(ago) => here.checked_sub(ago),
        None => here.checked_add(time.saturating_sub(now)),
    }
}

impl Dispatch<WpPresentation, ()> for Reports {
    fn event(
        state: &mut Self,
        _: &WpPresentation,
        event: wp_presentation::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_presentation::Event::ClockId { clk_id } = event {
            state.clock = i32::try_from(clk_id)
                .ok()
                .and_then(|id| ClockId::try_from(id).ok());
        }
    }
}

impl Dispatch<WpPresentationFeedback, u64> for Reports {
    fn event(
        state: &mut Self,
        _: &WpPresentationFeedback,
        event: wp_presentation_feedback::Event,
        frame: &u64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let wp_presentation_feedback::Event::Presented {
            tv_sec_hi,
            tv_sec_lo,
            tv_nsec,
            refresh,
            flags,
            ..
        } = event
        else {
            return;
        };
        let seconds = u64::from(tv_sec_hi) << 32 | u64::from(tv_sec_lo);
        let at = state
            .clock
            .and_then(|clock| instant(clock, Duration::new(seconds, tv_nsec)));
        if let Some(at) = at {
            state.shown.push(ShownFrame {
                frame: *frame,
                at,
                refresh: (refresh > 0).then(|| Duration::from_nanos(refresh.into())),
                evidence: ShownEvidence(match flags {
                    WEnum::Value(kind) => kind.bits(),
                    WEnum::Unknown(bits) => bits,
                }),
            });
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for Reports {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
