use std::sync::Arc;
use std::time::{Duration, Instant};

use tui_lipan::host::{ActivationOutcome, ActivationToken, Reply};
use winit::event_loop::OwnedDisplayHandle;
use winit::window::{UserAttentionType, Window};

const FOCUS_TIMEOUT: Duration = Duration::from_millis(400);

#[derive(Default)]
pub(crate) struct Activation {
    pending: Vec<(Instant, Reply<ActivationOutcome>)>,
}

impl Activation {
    pub(crate) fn request(
        &mut self,
        window: &Arc<Window>,
        display: &OwnedDisplayHandle,
        token: Option<ActivationToken>,
        reply: Reply<ActivationOutcome>,
    ) -> bool {
        if window.has_focus() {
            #[cfg(all(unix, not(target_os = "macos")))]
            if let Some(token) = token {
                x11::activate(window, token, false);
            }
            reply.answer(Ok(ActivationOutcome::Activated));
            return false;
        }
        let deadline = Instant::now() + FOCUS_TIMEOUT;
        if request_focus(window, display, token, deadline) {
            self.pending.push((deadline, reply));
            return false;
        }
        window.request_user_attention(Some(UserAttentionType::Informational));
        reply.answer(Ok(ActivationOutcome::AttentionRequested));
        true
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.pending.first().map(|(deadline, _)| *deadline)
    }

    /// Return whether attention was requested so the window can clear it when focus arrives.
    pub(crate) fn finish(&mut self, window: &Window, focused: bool, now: Instant) -> bool {
        let count = if focused {
            self.pending.len()
        } else {
            self.pending
                .partition_point(|(deadline, _)| *deadline <= now)
        };
        if count == 0 {
            return false;
        }
        let outcome = if focused {
            ActivationOutcome::Activated
        } else {
            window.request_user_attention(Some(UserAttentionType::Informational));
            ActivationOutcome::AttentionRequested
        };
        for (_, reply) in self.pending.drain(..count) {
            reply.answer(Ok(outcome));
        }
        !focused
    }
}

fn request_focus(
    window: &Arc<Window>,
    display: &OwnedDisplayHandle,
    token: Option<ActivationToken>,
    deadline: Instant,
) -> bool {
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

        if window
            .window_handle()
            .is_ok_and(|handle| matches!(handle.as_raw(), RawWindowHandle::Wayland(_)))
        {
            // Winit only accepts Wayland tokens while creating a window. An existing window
            // needs xdg_activation.activate on the same display connection as its surface.
            return token.is_some_and(|token| {
                let (window, display) = (window.clone(), display.clone());
                std::thread::Builder::new()
                    .name("wayland-activation".into())
                    .spawn(move || {
                        let _ = wayland::activate(&window, &display, token, deadline);
                    })
                    .is_ok()
            });
        }
        if let Some(token) = token
            && x11::activate(window, token, true)
        {
            return true;
        }
    }

    #[cfg(not(all(unix, not(target_os = "macos"))))]
    let _ = (display, token, deadline);

    window.set_minimized(false);
    window.focus_window();
    true
}

#[cfg(all(unix, not(target_os = "macos")))]
mod wayland;

#[cfg(all(unix, not(target_os = "macos")))]
mod x11;
