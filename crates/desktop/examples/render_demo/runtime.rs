use std::time::Instant;

use tui_lipan::TestBackend;
use tui_lipan::capture::{CapturedFrame, CursorShape};
use tui_lipan::core::event::{KeyCode, KeyMods, MouseEvent, MouseKind};
use tui_lipan::prelude::Rect;
use tui_lipan_desktop_text::PixelSize;
use tui_lipan_desktop_window::{Input, NativeKey, Pointer, ScrollDelta};

use crate::sample::{Appearance, STEP, Sample};

pub(crate) struct DemoRuntime {
    backend: TestBackend<Sample>,
    grid: [u16; 2],
    cell: [u32; 2],
    scroll_remainder: f64,
    focused: bool,
    deadline: Option<Instant>,
}

impl DemoRuntime {
    pub(crate) fn new(appearance: Appearance, grid: [u16; 2], cell: PixelSize) -> Self {
        Self {
            backend: TestBackend::new_with_app_and_viewport(
                appearance.app(),
                Sample(appearance),
                (),
                viewport(grid),
            ),
            grid,
            cell: [cell.width, cell.height],
            scroll_remainder: 0.0,
            focused: true,
            deadline: None,
        }
    }

    pub(crate) fn resize(&mut self, size: PixelSize, cell: PixelSize) {
        self.cell = [cell.width, cell.height];
        let axis = |pixels: u32, cell: u32| {
            u16::try_from((pixels / cell.max(1)).max(1)).unwrap_or(u16::MAX)
        };
        let grid = [axis(size.width, cell.width), axis(size.height, cell.height)];
        if self.grid != grid {
            self.grid = grid;
            self.backend.set_viewport(viewport(grid));
            self.backend.render();
        }
    }

    pub(crate) fn update(&mut self, now: Instant, input: &[Input]) -> tui_lipan::Result<()> {
        if self.deadline.is_some_and(|deadline| deadline <= now) {
            self.backend.advance(STEP);
            self.deadline = None;
        }
        for event in input {
            self.dispatch(event)?;
        }
        self.backend.pump()?;
        if self.backend.state().animating() && self.deadline.is_none() {
            self.deadline = Some(now + STEP);
        }
        Ok(())
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    pub(crate) fn exiting(&self) -> bool {
        self.backend.state().exit
    }

    pub(crate) fn capture(&self) -> CapturedFrame {
        let mut frame = self.backend.capture_frame();
        if let Some(cursor) = &mut frame.cursor
            && !self.focused
            && cursor.shape == CursorShape::Block
        {
            cursor.shape = CursorShape::HollowBlock;
        }
        frame
    }

    fn dispatch(&mut self, event: &Input) -> tui_lipan::Result<()> {
        match *event {
            Input::Key(ref key) => self.send_key(key)?,
            Input::Pointer {
                position,
                kind,
                mods,
            } => self.send_pointer(position, kind, mods)?,
            Input::Scroll {
                position,
                delta,
                mods,
            } => self.scroll(position, delta, mods)?,
            Input::Focused(focused) => {
                self.focused = focused;
                self.scroll_remainder = 0.0;
            }
            Input::PointerLeft => self.send_pointer(None, MouseKind::Moved, KeyMods::NONE)?,
            Input::ColorSchemeChanged(_)
            | Input::Clipboard(_)
            | Input::DragDrop(_)
            | Input::UrlOpened(_)
            | Input::Notification(_)
            | Input::TextCommit(_)
            | Input::CloseRequested => {}
        }
        Ok(())
    }

    fn send_key(&mut self, key: &NativeKey) -> tui_lipan::Result<()> {
        if !key.platform.state.is_pressed() {
            return Ok(());
        }
        // The current runtime has no text event. A multi-scalar platform commit
        // uses its text insertion path so a composed grapheme stays together.
        if let Some(text) = key.platform.text.as_deref()
            && text.chars().count() > 1
            && !text.chars().any(char::is_control)
            && key
                .lipan
                .is_none_or(|key| matches!(key.code, KeyCode::Char(_)))
        {
            self.backend.send_paste(text)?;
        } else if let Some(event) = key.lipan {
            if key.platform.repeat {
                self.backend.send_key_repeat(event)?;
            } else {
                self.backend.send_key(event)?;
            }
        }
        Ok(())
    }

    fn send_pointer(
        &mut self,
        position: Option<Pointer>,
        kind: MouseKind,
        mods: KeyMods,
    ) -> tui_lipan::Result<()> {
        let event = position.and_then(|position| position.event(self.cell, self.grid, kind, mods));
        if let Some(event) = event {
            self.backend.send_mouse(event)?;
        } else if matches!(
            kind,
            MouseKind::Moved | MouseKind::Drag(_) | MouseKind::Up(_)
        ) {
            let [x, y] = self.grid;
            self.backend.send_mouse(MouseEvent { x, y, kind, mods })?;
        }
        Ok(())
    }

    fn scroll(
        &mut self,
        position: Pointer,
        delta: ScrollDelta,
        mods: KeyMods,
    ) -> tui_lipan::Result<()> {
        if position.cell(self.cell, self.grid).is_none() {
            return Ok(());
        }
        let lines = match delta {
            ScrollDelta::Lines { y, .. } => f64::from(y),
            ScrollDelta::Pixels { y, .. } => y / f64::from(self.cell[1].max(1)),
        };
        if !lines.is_finite() {
            return Ok(());
        }
        self.scroll_remainder += lines;
        let steps = self.scroll_remainder.trunc();
        self.scroll_remainder -= steps;
        let kind = if steps > 0.0 {
            MouseKind::ScrollUp
        } else {
            MouseKind::ScrollDown
        };
        // One movement beyond either end of the grid can already scroll the demo's entire page.
        let mut remaining = steps.abs().min(f64::from(self.grid[1]));
        while remaining >= 1.0 {
            self.send_pointer(Some(position), kind, mods)?;
            remaining -= 1.0;
        }
        Ok(())
    }
}

fn viewport([w, h]: [u16; 2]) -> Rect {
    Rect { x: 0, y: 0, w, h }
}
