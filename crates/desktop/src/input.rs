use tui_lipan::core::event::MouseKind;
use tui_lipan::host::{
    HostEvent, HostModifiers, HostPointer, HostPointerKind, HostSize, PixelSize as HostPixelSize,
};
use tui_lipan_desktop_window::{CellPointer, DragDrop, Input, ScrollDelta};

/// Maximum discrete scroll notches emitted from a single scroll event.
const MAX_SCROLL_NOTCHES: i32 = 64;

/// Stateful translator from native window inputs to `tui-lipan` host events.
///
/// Tracks the last pointer cell (so button releases after leave still map cleanly) and accumulates
/// fractional line or pixel scroll deltas into discrete notches until `tui-lipan` gains a native
/// pixel-scroll event.
#[derive(Debug, Default)]
pub(crate) struct InputAdapter {
    last_cell: Option<CellPointer>,
    scroll_x: f64,
    scroll_y: f64,
}

impl InputAdapter {
    /// Translates one native window input into zero or more `tui-lipan` host events.
    pub(crate) fn translate(
        &mut self,
        input: &Input,
        cell_pixels: [u32; 2],
        grid: [u16; 2],
        out: &mut Vec<HostEvent>,
    ) {
        match input {
            Input::Key(key) => {
                out.push(HostEvent::Key(key.host));
                if let Some(text) = &key.text {
                    out.push(HostEvent::Paste(text.clone()));
                }
            }
            Input::TextCommit(text) => {
                if !text.is_empty() {
                    out.push(HostEvent::Paste(text.clone()));
                }
            }
            Input::Pointer {
                position,
                kind,
                mods,
            } => {
                let cell = position
                    .and_then(|pointer| pointer.cell(cell_pixels, grid))
                    .or_else(|| matches!(kind, MouseKind::Up(_)).then_some(self.last_cell)?);
                if let Some(cell) = cell {
                    self.last_cell = Some(cell);
                    out.push(HostEvent::Pointer(make_pointer(
                        map_mouse_kind(*kind),
                        cell,
                        cell_pixels,
                        HostModifiers::from(*mods),
                    )));
                }
            }
            Input::PointerLeft => {
                self.scroll_x = 0.0;
                self.scroll_y = 0.0;
                out.push(HostEvent::PointerLeft);
            }
            Input::Scroll {
                position,
                delta,
                mods,
            } => {
                if let Some(cell) = position.cell(cell_pixels, grid) {
                    self.last_cell = Some(cell);
                    self.push_scroll(*delta, cell, cell_pixels, HostModifiers::from(*mods), out);
                }
            }
            Input::Focused(focused) => {
                if !focused {
                    self.scroll_x = 0.0;
                    self.scroll_y = 0.0;
                }
                out.push(HostEvent::Focus(*focused));
            }
            Input::DragDrop(DragDrop::DroppedFiles(paths)) => {
                if !paths.is_empty() {
                    out.push(HostEvent::FilesDropped(paths.clone()));
                }
            }
            Input::CloseRequested => out.push(HostEvent::CloseRequested),
            // Handled at the frontend level (color scheme / palette sync and async service replies)
            // or ignored (coordinate-less file hover/cancel) without producing host input events.
            Input::DragDrop(DragDrop::HoveredFiles(_) | DragDrop::Cancelled)
            | Input::ColorSchemeChanged(_)
            | Input::Clipboard(_)
            | Input::UrlOpened(_)
            | Input::Notification(_) => {}
        }
    }

    pub(crate) fn reset_scroll(&mut self) {
        self.scroll_x = 0.0;
        self.scroll_y = 0.0;
    }

    fn push_scroll(
        &mut self,
        delta: ScrollDelta,
        cell: CellPointer,
        cell_pixels: [u32; 2],
        modifiers: HostModifiers,
        out: &mut Vec<HostEvent>,
    ) {
        let (dx, dy) = match delta {
            ScrollDelta::Lines { x, y } => (f64::from(x), f64::from(y)),
            ScrollDelta::Pixels { x, y } => (
                x / f64::from(cell_pixels[0].max(1)),
                y / f64::from(cell_pixels[1].max(1)),
            ),
        };

        let y_notches = accumulate_notches(&mut self.scroll_y, dy);
        let y_kind = if y_notches > 0 {
            HostPointerKind::ScrollUp
        } else {
            HostPointerKind::ScrollDown
        };
        for _ in 0..y_notches.unsigned_abs() {
            out.push(HostEvent::Pointer(make_pointer(
                y_kind,
                cell,
                cell_pixels,
                modifiers,
            )));
        }

        let x_notches = accumulate_notches(&mut self.scroll_x, dx);
        let x_kind = if x_notches > 0 {
            HostPointerKind::ScrollLeft
        } else {
            HostPointerKind::ScrollRight
        };
        for _ in 0..x_notches.unsigned_abs() {
            out.push(HostEvent::Pointer(make_pointer(
                x_kind,
                cell,
                cell_pixels,
                modifiers,
            )));
        }
    }
}

/// Builds a `HostSize` carrying both the grid dimensions and cell size in physical pixels.
pub(crate) fn host_resize(grid: [u16; 2], cell_pixels: [u32; 2]) -> HostSize {
    let mut size = HostSize::new(grid[0].max(1), grid[1].max(1));
    size.cell_size = Some(HostPixelSize {
        width: cell_pixels[0].max(1),
        height: cell_pixels[1].max(1),
    });
    size
}

/// Computes the grid dimensions `(columns, rows)` that fit inside `physical_size` for `cell_pixels`.
pub(crate) fn grid_for_pixels(physical_size: [u32; 2], cell_pixels: [u32; 2]) -> [u16; 2] {
    let columns = (physical_size[0] / cell_pixels[0].max(1)).clamp(1, u32::from(u16::MAX));
    let rows = (physical_size[1] / cell_pixels[1].max(1)).clamp(1, u32::from(u16::MAX));
    [
        u16::try_from(columns).unwrap_or(u16::MAX),
        u16::try_from(rows).unwrap_or(u16::MAX),
    ]
}

#[allow(clippy::cast_possible_truncation)]
fn accumulate_notches(accumulator: &mut f64, delta: f64) -> i32 {
    if !delta.is_finite() || delta == 0.0 {
        return 0;
    }
    if (*accumulator > 0.0 && delta < 0.0) || (*accumulator < 0.0 && delta > 0.0) {
        *accumulator = 0.0;
    }
    *accumulator += delta;
    let whole = accumulator.trunc();
    *accumulator -= whole;
    (whole as i32).clamp(-MAX_SCROLL_NOTCHES, MAX_SCROLL_NOTCHES)
}

const fn map_mouse_kind(kind: MouseKind) -> HostPointerKind {
    match kind {
        MouseKind::Down(button) => HostPointerKind::Down(button),
        MouseKind::Up(button) => HostPointerKind::Up(button),
        MouseKind::Drag(button) => HostPointerKind::Drag(button),
        MouseKind::Moved => HostPointerKind::Moved,
        MouseKind::ScrollUp => HostPointerKind::ScrollUp,
        MouseKind::ScrollDown => HostPointerKind::ScrollDown,
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn make_pointer(
    kind: HostPointerKind,
    cell: CellPointer,
    cell_pixels: [u32; 2],
    modifiers: HostModifiers,
) -> HostPointer {
    let max_x = f64::from(cell_pixels[0].saturating_sub(1).min(u32::from(u16::MAX)));
    let max_y = f64::from(cell_pixels[1].saturating_sub(1).min(u32::from(u16::MAX)));
    let sub_x = cell.offset.x.floor().clamp(0.0, max_x) as u16;
    let sub_y = cell.offset.y.floor().clamp(0.0, max_y) as u16;
    let mut pointer = HostPointer::new(kind, cell.column, cell.row);
    pointer.sub_cell = Some((sub_x, sub_y));
    pointer.modifiers = modifiers;
    pointer
}

#[cfg(test)]
mod tests {
    use tui_lipan::core::event::{KeyMods, MouseButton};
    use tui_lipan_desktop_window::Pointer;

    use super::*;

    #[test]
    fn pixel_scroll_accumulates_fractional_deltas_and_resets_on_reversal() {
        let mut adapter = InputAdapter::default();
        let cell = [10, 20];
        let grid = [80, 24];
        let pos = Pointer { x: 25.0, y: 45.0 };
        let mut out = Vec::new();

        // 12px is less than one 20px row: no notch yet.
        adapter.translate(
            &Input::Scroll {
                position: pos,
                delta: ScrollDelta::Pixels { x: 0.0, y: -12.0 },
                mods: KeyMods::NONE,
            },
            cell,
            grid,
            &mut out,
        );
        assert!(out.is_empty());

        // Another -12px crosses -20px (-24px total -> 1 down notch, -0.2 remainder).
        adapter.translate(
            &Input::Scroll {
                position: pos,
                delta: ScrollDelta::Pixels { x: 0.0, y: -12.0 },
                mods: KeyMods::NONE,
            },
            cell,
            grid,
            &mut out,
        );
        assert_eq!(out.len(), 1);
        assert!(matches!(
            out[0],
            HostEvent::Pointer(HostPointer {
                kind: HostPointerKind::ScrollDown,
                column: 2,
                row: 2,
                sub_cell: Some((5, 5)),
                ..
            })
        ));
        out.clear();

        // Reversing direction discards the -0.2 remainder so +20px emits 1 up notch immediately.
        adapter.translate(
            &Input::Scroll {
                position: pos,
                delta: ScrollDelta::Pixels { x: 0.0, y: 20.0 },
                mods: KeyMods::SHIFT,
            },
            cell,
            grid,
            &mut out,
        );
        assert_eq!(out.len(), 1);
        assert!(matches!(
            out[0],
            HostEvent::Pointer(HostPointer {
                kind: HostPointerKind::ScrollUp,
                modifiers,
                ..
            }) if modifiers.shift
        ));
        out.clear();

        // Horizontal scroll: positive x reveals content to the left; negative x to the right.
        adapter.translate(
            &Input::Scroll {
                position: pos,
                delta: ScrollDelta::Pixels { x: -20.0, y: 0.0 },
                mods: KeyMods::NONE,
            },
            cell,
            grid,
            &mut out,
        );
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|event| matches!(
            event,
            HostEvent::Pointer(HostPointer {
                kind: HostPointerKind::ScrollRight,
                ..
            })
        )));
    }

    #[test]
    fn pointer_release_after_leave_uses_last_cell_and_ime_commit_becomes_paste() {
        let mut adapter = InputAdapter::default();
        let mut out = Vec::new();
        adapter.translate(
            &Input::Pointer {
                position: Some(Pointer { x: 14.9, y: 39.1 }),
                kind: MouseKind::Down(MouseButton::Left),
                mods: KeyMods::CTRL,
            },
            [10, 20],
            [10, 10],
            &mut out,
        );
        assert!(matches!(
            out[0],
            HostEvent::Pointer(HostPointer {
                kind: HostPointerKind::Down(MouseButton::Left),
                column: 1,
                row: 1,
                sub_cell: Some((4, 19)),
                modifiers,
                ..
            }) if modifiers.ctrl
        ));
        out.clear();

        adapter.translate(&Input::PointerLeft, [10, 20], [10, 10], &mut out);
        adapter.translate(
            &Input::Pointer {
                position: None,
                kind: MouseKind::Up(MouseButton::Left),
                mods: KeyMods::NONE,
            },
            [10, 20],
            [10, 10],
            &mut out,
        );
        assert!(matches!(out[0], HostEvent::PointerLeft));
        assert!(matches!(
            out[1],
            HostEvent::Pointer(HostPointer {
                kind: HostPointerKind::Up(MouseButton::Left),
                column: 1,
                row: 1,
                ..
            })
        ));
        out.clear();

        adapter.translate(
            &Input::TextCommit(String::from("日本語")),
            [10, 20],
            [10, 10],
            &mut out,
        );
        assert_eq!(out, vec![HostEvent::Paste(String::from("日本語"))]);
    }

    #[test]
    fn dropped_files_emit_files_dropped_event() {
        use std::path::PathBuf;

        let mut adapter = InputAdapter::default();
        let mut out = Vec::new();
        let paths = vec![PathBuf::from("/tmp/hello.txt")];
        adapter.translate(
            &Input::DragDrop(DragDrop::DroppedFiles(paths.clone())),
            [10, 20],
            [10, 10],
            &mut out,
        );
        assert_eq!(out, vec![HostEvent::FilesDropped(paths)]);
    }
}
