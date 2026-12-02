use tui_lipan::core::event::MouseKind;
use tui_lipan::host::{
    HostEvent, HostKey, HostModifiers, HostPointer, HostPointerKind, HostScroll, HostSize,
    PixelSize as HostPixelSize, ScrollDelta as HostScrollDelta,
};
use tui_lipan_desktop_window::{CellPointer, DragDrop, Input, ScrollDelta};

/// Stateful translator from native window inputs to `tui-lipan` host events.
///
/// Tracks the last pointer cell so button releases delivered after `PointerLeft` still map to the
/// cell where the press began.
#[derive(Debug, Default)]
pub(crate) struct InputAdapter {
    last_cell: Option<CellPointer>,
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
            Input::Key(key) => translate_key(key.host, key.text.as_deref(), out),
            Input::TextCommit(text) => {
                if !text.is_empty() {
                    out.push(HostEvent::Text(text.clone()));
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
            Input::PointerLeft => out.push(HostEvent::PointerLeft),
            Input::Scroll {
                position,
                delta,
                mods,
            } => {
                if let Some(cell) = position.cell(cell_pixels, grid) {
                    self.last_cell = Some(cell);
                    if let Some(host_delta) = map_scroll_delta(*delta) {
                        out.push(HostEvent::Scroll(make_scroll(
                            host_delta,
                            cell,
                            cell_pixels,
                            HostModifiers::from(*mods),
                        )));
                    }
                }
            }
            Input::Focused(focused) => out.push(HostEvent::Focus(*focused)),
            Input::DragDrop(DragDrop::DroppedFiles(paths)) => {
                if !paths.is_empty() {
                    out.push(HostEvent::FilesDropped(paths.clone()));
                }
            }
            Input::CloseRequested => out.push(HostEvent::CloseRequested),
            Input::SemanticAction(action) => out.push(HostEvent::SemanticAction(action.clone())),
            // Handled at the frontend level (color scheme / palette sync and async service replies)
            // or ignored (coordinate-less file hover/cancel) without producing host input events.
            Input::DragDrop(DragDrop::HoveredFiles(_) | DragDrop::Cancelled)
            | Input::ColorSchemeChanged(_)
            | Input::Clipboard(_)
            | Input::UrlOpened(_)
            | Input::Notification(_) => {}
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

/// Reports entered key input as either `HostEvent::Text` or `HostEvent::Key`, never both.
fn translate_key(host: HostKey, text: Option<&str>, out: &mut Vec<HostEvent>) {
    if let Some(text) = text {
        if !text.is_empty() {
            out.push(HostEvent::Text(text.to_owned()));
        }
    } else {
        out.push(HostEvent::Key(host));
    }
}

fn map_scroll_delta(delta: ScrollDelta) -> Option<HostScrollDelta> {
    match delta {
        ScrollDelta::Lines { x, y } => {
            let x = f64::from(x);
            let y = f64::from(y);
            (x.is_finite() && y.is_finite() && (x != 0.0 || y != 0.0))
                .then_some(HostScrollDelta::Notches { x, y })
        }
        ScrollDelta::Pixels { x, y } => (x.is_finite() && y.is_finite() && (x != 0.0 || y != 0.0))
            .then_some(HostScrollDelta::Pixels { x, y }),
    }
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
fn cell_sub_pixel(cell: CellPointer, cell_pixels: [u32; 2]) -> (u16, u16) {
    let max_x = f64::from(cell_pixels[0].saturating_sub(1).min(u32::from(u16::MAX)));
    let max_y = f64::from(cell_pixels[1].saturating_sub(1).min(u32::from(u16::MAX)));
    let sub_x = cell.offset.x.floor().clamp(0.0, max_x) as u16;
    let sub_y = cell.offset.y.floor().clamp(0.0, max_y) as u16;
    (sub_x, sub_y)
}

fn make_pointer(
    kind: HostPointerKind,
    cell: CellPointer,
    cell_pixels: [u32; 2],
    modifiers: HostModifiers,
) -> HostPointer {
    let mut pointer = HostPointer::new(kind, cell.column, cell.row);
    pointer.sub_cell = Some(cell_sub_pixel(cell, cell_pixels));
    pointer.modifiers = modifiers;
    pointer
}

fn make_scroll(
    delta: HostScrollDelta,
    cell: CellPointer,
    cell_pixels: [u32; 2],
    modifiers: HostModifiers,
) -> HostScroll {
    let mut scroll = HostScroll::new(delta, cell.column, cell.row);
    scroll.sub_cell = Some(cell_sub_pixel(cell, cell_pixels));
    scroll.modifiers = modifiers;
    scroll
}

#[cfg(test)]
mod tests {
    use tui_lipan::core::event::{KeyMods, MouseButton};
    use tui_lipan_desktop_window::Pointer;

    use super::*;

    #[test]
    fn scroll_maps_lines_natural_signs_and_drops_invalid_deltas() {
        let mut adapter = InputAdapter::default();
        let grid = [80, 24];
        let mut out = Vec::new();

        // Fractional line delta passes through unrounded as Notches, preserving signs (+y up, +x left).
        adapter.translate(
            &Input::Scroll {
                position: Pointer { x: 25.0, y: 45.0 },
                delta: ScrollDelta::Lines { x: 0.25, y: -0.5 },
                mods: KeyMods::SHIFT,
            },
            [10, 20],
            grid,
            &mut out,
        );
        assert_eq!(out.len(), 1);
        assert!(matches!(
            out[0],
            HostEvent::Scroll(HostScroll {
                delta: HostScrollDelta::Notches { x, y },
                column: 2,
                row: 2,
                sub_cell: Some((5, 5)),
                modifiers,
                ..
            }) if (x - 0.25).abs() < f64::EPSILON
                && (y - (-0.5)).abs() < f64::EPSILON
                && modifiers.shift
        ));
        out.clear();

        // Natural scrolling reverses the platform delta sign and is passed through untouched.
        adapter.translate(
            &Input::Scroll {
                position: Pointer { x: 25.0, y: 45.0 },
                delta: ScrollDelta::Pixels { x: 4.0, y: -9.5 },
                mods: KeyMods::NONE,
            },
            [10, 20],
            grid,
            &mut out,
        );
        assert!(matches!(
            out[0],
            HostEvent::Scroll(HostScroll {
                delta: HostScrollDelta::Pixels { x, y },
                ..
            }) if (x - 4.0).abs() < f64::EPSILON && (y - (-9.5)).abs() < f64::EPSILON
        ));
        out.clear();

        // Zero and non-finite deltas are dropped.
        for bad in [
            ScrollDelta::Lines { x: 0.0, y: 0.0 },
            ScrollDelta::Pixels {
                x: f64::NAN,
                y: 1.0,
            },
            ScrollDelta::Pixels {
                x: 0.0,
                y: f64::INFINITY,
            },
        ] {
            adapter.translate(
                &Input::Scroll {
                    position: Pointer { x: 25.0, y: 45.0 },
                    delta: bad,
                    mods: KeyMods::NONE,
                },
                [10, 20],
                grid,
                &mut out,
            );
        }
        assert!(out.is_empty());
    }

    #[test]
    fn scroll_maps_pixels_unrounded_across_scales() {
        let mut adapter = InputAdapter::default();
        let grid = [80, 24];
        let mut out = Vec::new();

        // Pixel delta at 1x vs 2x scale: physical position and physical delta map to the same cell
        // with scaled sub-cell offset and unrounded physical pixel delta on both axes.
        for (scale, cell, pos, dx, dy, expected_sub) in [
            (
                1.0_f64,
                [10, 20],
                Pointer { x: 25.0, y: 45.0 },
                -6.5,
                12.25,
                (5, 5),
            ),
            (
                2.0_f64,
                [20, 40],
                Pointer { x: 50.0, y: 90.0 },
                -13.0,
                24.5,
                (10, 10),
            ),
        ] {
            adapter.translate(
                &Input::Scroll {
                    position: pos,
                    delta: ScrollDelta::Pixels { x: dx, y: dy },
                    mods: KeyMods::NONE,
                },
                cell,
                grid,
                &mut out,
            );
            assert_eq!(out.len(), 1, "scale={scale}");
            assert!(
                matches!(
                    out[0],
                    HostEvent::Scroll(HostScroll {
                        delta: HostScrollDelta::Pixels { x, y },
                        column: 2,
                        row: 2,
                        sub_cell: Some(sub),
                        ..
                    }) if (x - dx).abs() < f64::EPSILON
                        && (y - dy).abs() < f64::EPSILON
                        && sub == expected_sub
                ),
                "unexpected scroll event at scale={scale}: {:?}",
                out[0]
            );
            out.clear();
        }
    }

    #[test]
    fn pointer_release_after_leave_uses_last_cell_and_ime_commit_becomes_text() {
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
        assert_eq!(out, vec![HostEvent::Text(String::from("日本語"))]);
    }

    #[test]
    fn key_with_text_emits_only_text_never_both_key_and_text() {
        use tui_lipan::core::event::KeyCode;
        use tui_lipan::host::{HostKeyCode, KeyEventKind};

        let mut out = Vec::new();
        let multi = HostKey::new(HostKeyCode::Other, KeyEventKind::Press, HostModifiers::NONE);
        translate_key(multi, Some("e\u{0301}"), &mut out);
        assert_eq!(out, vec![HostEvent::Text(String::from("e\u{0301}"))]);
        out.clear();

        let single = HostKey::new(
            HostKeyCode::Key(KeyCode::Char('a')),
            KeyEventKind::Press,
            HostModifiers::NONE,
        );
        translate_key(single, None, &mut out);
        assert_eq!(out, vec![HostEvent::Key(single)]);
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
