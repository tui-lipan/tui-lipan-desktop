//! The opt-in timing log: every presented frame, and each key press on its way to the display.
//!
//! `docs/getting-started.md` describes the lines for readers of the log.

use std::fmt::Write as _;
use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::PathBuf;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use tui_lipan::host::HostWindowId;
use tui_lipan_desktop_render::PresentTiming;
use tui_lipan_desktop_window::{PresentationFeedback, ShownFrame, Viewport};

/// The earliest key press that no presented frame shows yet.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PendingKey {
    key_at: Instant,
    update_at: Instant,
    handled_at: Instant,
    /// Updates since the key arrived. The first one handled it.
    updates: u32,
}

impl PendingKey {
    pub(crate) fn new(key_at: Instant, update_at: Instant) -> Self {
        Self {
            key_at,
            update_at,
            handled_at: update_at,
            updates: 0,
        }
    }

    /// The app finished an update.
    pub(crate) fn updated(&mut self) {
        if self.updates == 0 {
            self.handled_at = Instant::now();
        }
        self.updates = self.updates.saturating_add(1);
    }
}

/// When a new frame's cells were ready.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Painted {
    /// tui-lipan laid out and painted the cells.
    pub(crate) cells_at: Instant,
    /// The cells became a scene.
    pub(crate) scene_at: Instant,
}

/// When a presented frame passed each step.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FrameSteps {
    pub(crate) draw_at: Instant,
    pub(crate) painted: Painted,
    pub(crate) present: PresentTiming,
}

/// Follows one window's frames, and the keys they show, to the display.
pub(crate) struct DisplayTrace {
    feedback: Option<PresentationFeedback>,
    /// The number of the last frame handed to the display.
    frame: u64,
    waiting: WaitingKeys,
}

impl DisplayTrace {
    pub(crate) fn new(feedback: Option<PresentationFeedback>) -> Self {
        Self {
            feedback,
            frame: 0,
            waiting: WaitingKeys::default(),
        }
    }

    /// A frame is about to be handed to the display.
    pub(crate) fn before_present(&mut self) {
        self.frame += 1;
        if let Some(feedback) = &self.feedback {
            feedback.request(self.frame);
        }
    }
}

/// Keys whose frame was handed over but not reported as shown, with that frame.
#[derive(Default)]
struct WaitingKeys(Vec<(u64, Instant)>);

impl WaitingKeys {
    /// Takes the keys that `frame` made visible: its own, and those of frames it replaced.
    fn shown_by(&mut self, frame: u64) -> Vec<(u64, Instant)> {
        self.0.extract_if(.., |(own, _)| *own <= frame).collect()
    }
}

pub(crate) struct MetricsLog {
    path: Option<PathBuf>,
    started_at: Instant,
    first_frame_logged: bool,
}

impl MetricsLog {
    pub(crate) fn new(path: Option<PathBuf>, started_at: Instant) -> Self {
        Self {
            path,
            started_at,
            first_frame_logged: false,
        }
    }

    pub(crate) fn is_enabled(&self) -> bool {
        self.path.is_some()
    }

    fn append(&self, line: &str) {
        if let Some(path) = &self.path
            && let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path)
        {
            let _ = file.write_all(line.as_bytes());
        }
    }

    pub(crate) fn record_present(&mut self, id: HostWindowId, viewport: Viewport, grid: [u16; 2]) {
        if !self.is_enabled() {
            return;
        }
        let start = if self.first_frame_logged {
            String::from("frame")
        } else {
            self.first_frame_logged = true;
            let cold_start = self.started_at.elapsed().as_micros();
            format!("first_frame cold_start_us={cold_start}")
        };
        let [width, height] = viewport.physical_size;
        let [cols, rows] = grid;
        self.append(&format!(
            "{start} window={} scale={} width={width} height={height} cols={cols} rows={rows}\n",
            id.0, viewport.scale,
        ));
    }

    /// Log the way of `key` to the frame that `trace` last handed to the display.
    pub(crate) fn record_key(
        &self,
        id: HostWindowId,
        trace: &mut DisplayTrace,
        key: PendingKey,
        steps: &FrameSteps,
    ) {
        let unix = SystemTime::now()
            .checked_sub(key.key_at.elapsed())
            .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
            .unwrap_or_default();
        let mut line = format!(
            "key window={} frame={} at_unix_us={} updates={}",
            id.0,
            trace.frame,
            unix.as_micros(),
            key.updates,
        );
        for (name, at) in [
            ("update", key.update_at),
            ("handled", key.handled_at),
            ("draw", steps.draw_at),
            ("painted", steps.painted.cells_at),
            ("scene", steps.painted.scene_at),
            ("drawn", steps.present.drawn),
            ("acquired", steps.present.acquired),
            ("submitted", steps.present.submitted),
            ("queued", steps.present.queued),
        ] {
            let _ = write!(line, " {name}_us={}", since(key.key_at, at));
        }
        let expected = if trace.feedback.is_some() {
            trace.waiting.0.push((trace.frame, key.key_at));
            "pending"
        } else {
            "unmeasured"
        };
        let _ = writeln!(line, " visible={expected}");
        self.append(&line);
    }

    /// Log the keys that became visible since the last call.
    pub(crate) fn record_visible(&self, id: HostWindowId, trace: &mut DisplayTrace) {
        let Some(feedback) = &mut trace.feedback else {
            return;
        };
        for shown in feedback.poll() {
            let ShownFrame {
                frame: shown_in,
                at,
                refresh,
                evidence,
            } = shown;
            for (frame, key_at) in trace.waiting.shown_by(shown_in) {
                self.append(&format!(
                    "visible window={} frame={frame} shown_in={shown_in} visible_us={} \
                     refresh_us={} evidence={evidence}\n",
                    id.0,
                    since(key_at, at),
                    refresh.unwrap_or_default().as_micros(),
                ));
            }
        }
    }
}

fn since(start: Instant, at: Instant) -> u128 {
    at.saturating_duration_since(start).as_micros()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_in_a_replaced_frame_becomes_visible_with_the_next_shown_one() {
        let at = Instant::now();
        let mut waiting = WaitingKeys(vec![(3, at), (4, at), (7, at)]);
        assert_eq!(waiting.shown_by(2), []);
        assert_eq!(waiting.shown_by(5), [(3, at), (4, at)]);
        assert_eq!(waiting.shown_by(5), []);
        assert_eq!(waiting.shown_by(7), [(7, at)]);
    }
}
