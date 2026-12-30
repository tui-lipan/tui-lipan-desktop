use tui_lipan::core::event::{KeyMods, MouseKind};
use tui_lipan::dnd::{DragPosition, TerminalEvent};
use tui_lipan::host::{
    HostEvent, HostPointer, HostPointerKind, HostScroll, HostSize, PixelSize as HostPixelSize,
    Preedit, ScrollDelta as HostScrollDelta,
};
use tui_lipan_desktop_window::{CellPointer, DndInput, Input, NativeKey, Pointer, ScrollDelta};

/// Stateful translator from native window inputs to `tui-lipan` host events.
///
/// Tracks the last pointer cell so button releases delivered after `PointerLeft` still map to the
/// cell where the press began.
#[derive(Debug, Default)]
pub(crate) struct InputAdapter {
    last_cell: Option<CellPointer>,
    origin: [u32; 2],
    window_size: [u32; 2],
}

impl InputAdapter {
    pub(crate) fn set_content_origin(&mut self, origin: [u32; 2]) {
        self.origin = origin;
    }

    pub(crate) fn set_window_size(&mut self, size: [u32; 2]) {
        self.window_size = size;
    }

    fn is_outside_window(&self, pointer: Pointer, cell_pixels: [u32; 2], grid: [u16; 2]) -> bool {
        let [w, h] = if self.window_size == [0, 0] {
            [
                self.origin[0]
                    .saturating_mul(2)
                    .saturating_add(u32::from(grid[0]).saturating_mul(cell_pixels[0])),
                self.origin[1]
                    .saturating_mul(2)
                    .saturating_add(u32::from(grid[1]).saturating_mul(cell_pixels[1])),
            ]
        } else {
            self.window_size
        };
        pointer.x < 0.0 || pointer.y < 0.0 || pointer.x >= f64::from(w) || pointer.y >= f64::from(h)
    }

    fn content_pointer(&self, pointer: Pointer) -> Pointer {
        Pointer {
            x: pointer.x - f64::from(self.origin[0]),
            y: pointer.y - f64::from(self.origin[1]),
        }
    }

    /// Set where a drag event happened: its cell, and its pixel within the content.
    fn place_drag(
        &self,
        event: &mut TerminalEvent,
        position: Option<Pointer>,
        cell_pixels: [u32; 2],
        grid: [u16; 2],
    ) {
        let (TerminalEvent::DragOver { position: at, .. }
        | TerminalEvent::Drop { position: at, .. }
        | TerminalEvent::DragGesture { position: at }) = event
        else {
            return;
        };
        // Positionless events and window padding must not select an edge pane.
        let content = position.map_or(Pointer { x: -1., y: -1. }, |p| self.content_pointer(p));
        let cell = content.cell(cell_pixels, grid);
        *at = DragPosition {
            cell_x: cell.map_or(u32::MAX, |cell| u32::from(cell.column)),
            cell_y: cell.map_or(u32::MAX, |cell| u32::from(cell.row)),
            pixel_x: whole_pixel(content.x),
            pixel_y: whole_pixel(content.y),
        };
    }

    /// Translates one native window input into zero or more `tui-lipan` host events.
    pub(crate) fn translate(
        &mut self,
        input: &Input,
        cell_pixels: [u32; 2],
        grid: [u16; 2],
        out: &mut Vec<HostEvent>,
    ) {
        match input {
            Input::Key(key) => translate_key(key, out),
            Input::TextCommit(text) => {
                if !text.is_empty() {
                    out.push(HostEvent::Text(text.clone()));
                }
            }
            Input::Preedit { text, cursor } => {
                out.push(HostEvent::Preedit(Preedit::new(text.clone(), *cursor)));
            }
            Input::Pointer {
                position,
                kind,
                mods,
            } => {
                let Some(host_kind) = map_mouse_kind(*kind) else {
                    return;
                };
                let inside_cell = position
                    .and_then(|pointer| self.content_pointer(pointer).cell(cell_pixels, grid));
                if let Some(cell) = inside_cell {
                    self.last_cell = Some(cell);
                    out.push(HostEvent::Pointer(make_pointer(
                        host_kind,
                        cell,
                        cell_pixels,
                        *mods,
                        false,
                    )));
                } else if matches!(kind, MouseKind::Drag(_) | MouseKind::Up(_)) {
                    let outside =
                        position.is_none_or(|p| self.is_outside_window(p, cell_pixels, grid));
                    let clamped = position
                        .and_then(|pointer| {
                            self.content_pointer(pointer)
                                .clamped_cell(cell_pixels, grid)
                        })
                        .or(self.last_cell);
                    if let Some(cell) = clamped {
                        self.last_cell = Some(cell);
                        out.push(HostEvent::Pointer(make_pointer(
                            host_kind,
                            cell,
                            cell_pixels,
                            *mods,
                            outside,
                        )));
                    }
                } else if self.origin != [0, 0] && matches!(kind, MouseKind::Moved) {
                    out.push(HostEvent::PointerLeft);
                }
            }
            Input::PointerLeft => out.push(HostEvent::PointerLeft),
            Input::Scroll {
                position,
                delta,
                mods,
            } => {
                if let Some(cell) = self.content_pointer(*position).cell(cell_pixels, grid) {
                    self.last_cell = Some(cell);
                    if let Some(host_delta) = map_scroll_delta(*delta) {
                        out.push(HostEvent::Scroll(make_scroll(
                            host_delta,
                            cell,
                            cell_pixels,
                            *mods,
                        )));
                    }
                }
            }
            Input::Focused(focused) => out.push(HostEvent::Focus(*focused)),
            Input::DragAndDrop(DndInput::Files(paths)) => {
                if !paths.is_empty() {
                    out.push(HostEvent::FilesDropped(paths.clone()));
                }
            }
            Input::DragAndDrop(DndInput::Event { event, position }) => {
                let mut event = event.clone();
                self.place_drag(&mut event.event, *position, cell_pixels, grid);
                out.push(HostEvent::DragAndDrop(event));
            }
            Input::CloseRequested => out.push(HostEvent::CloseRequested),
            Input::SemanticAction(action) => out.push(HostEvent::SemanticAction(action.clone())),
            // Handled at the frontend level (color scheme / text scale sync and async service
            // replies) without producing host input events.
            Input::ColorSchemeChanged(_)
            | Input::TextScaleChanged(_)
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

/// Reports a key, or the text it typed when that is too long to travel with it.
fn translate_key(key: &NativeKey, out: &mut Vec<HostEvent>) {
    match &key.long_text {
        Some(text) => out.push(HostEvent::Text(text.clone())),
        None => out.push(HostEvent::Key(key.key)),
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

/// `None` for a kind this version does not know.
const fn map_mouse_kind(kind: MouseKind) -> Option<HostPointerKind> {
    Some(match kind {
        MouseKind::Down(button) => HostPointerKind::Down(button),
        MouseKind::Up(button) => HostPointerKind::Up(button),
        MouseKind::Drag(button) => HostPointerKind::Drag(button),
        MouseKind::Moved => HostPointerKind::Moved,
        MouseKind::ScrollUp => HostPointerKind::ScrollUp,
        MouseKind::ScrollDown => HostPointerKind::ScrollDown,
        _ => return None,
    })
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
    modifiers: KeyMods,
    outside: bool,
) -> HostPointer {
    let mut pointer = HostPointer::new(kind, cell.column, cell.row);
    pointer.sub_cell = Some(cell_sub_pixel(cell, cell_pixels));
    pointer.outside = outside;
    pointer.modifiers = modifiers;
    pointer
}

fn make_scroll(
    delta: HostScrollDelta,
    cell: CellPointer,
    cell_pixels: [u32; 2],
    modifiers: KeyMods,
) -> HostScroll {
    let mut scroll = HostScroll::new(delta, cell.column, cell.row);
    scroll.sub_cell = Some(cell_sub_pixel(cell, cell_pixels));
    scroll.modifiers = modifiers;
    scroll
}

/// Match the pointer's containing pixel, including negative offsets in the padding.
#[allow(clippy::cast_possible_truncation)]
fn whole_pixel(value: f64) -> i32 {
    value.floor() as i32
}

#[cfg(test)]
mod tests {
    use tui_lipan::core::event::MouseButton;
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
    fn dropped_files_emit_files_dropped_event() {
        use std::path::PathBuf;

        let mut adapter = InputAdapter::default();
        let mut out = Vec::new();
        let paths = vec![PathBuf::from("/tmp/hello.txt")];
        adapter.translate(
            &Input::DragAndDrop(DndInput::Files(paths.clone())),
            [10, 20],
            [10, 10],
            &mut out,
        );
        assert_eq!(out, vec![HostEvent::FilesDropped(paths)]);
    }

    #[test]
    fn drag_positions_never_round_into_the_next_pane_or_snap_to_an_edge() {
        let mut adapter = InputAdapter::default();
        adapter.set_content_origin([16, 12]);
        let at = |pointer| {
            let mut event = TerminalEvent::Drop {
                position: DragPosition::default(),
                operations: tui_lipan::dnd::DropOperations::COPY,
                mimes: Vec::new(),
            };
            adapter.place_drag(&mut event, pointer, [10, 20], [8, 2]);
            let TerminalEvent::Drop { position, .. } = event else {
                unreachable!()
            };
            position
        };
        let last = at(Some(Pointer { x: 55.9, y: 31.7 }));
        assert_eq!(
            (last.cell_x, last.cell_y, last.pixel_x, last.pixel_y),
            (3, 0, 39, 19)
        );
        let padding = at(Some(Pointer { x: 15.9, y: 13.0 }));
        assert_eq!((padding.cell_x, padding.pixel_x), (u32::MAX, -1));
        assert_eq!(at(None).cell_y, u32::MAX);
    }

    #[test]
    fn pointer_hit_testing_respects_content_origin_insets() {
        let mut adapter = InputAdapter::default();
        adapter.set_content_origin([16, 12]);
        let mut out = Vec::new();

        // Pointer inside top/left padding emits PointerLeft rather than clamping into cell (0, 0).
        adapter.translate(
            &Input::Pointer {
                position: Some(Pointer { x: 8.0, y: 6.0 }),
                kind: MouseKind::Moved,
                mods: KeyMods::NONE,
            },
            [9, 20],
            [80, 24],
            &mut out,
        );
        assert_eq!(out, vec![HostEvent::PointerLeft]);

        // Pointer at content origin + (2 cells + 3px, 1 cell + 5px) hits cell (2, 1) at (3, 5).
        out.clear();
        adapter.translate(
            &Input::Pointer {
                position: Some(Pointer {
                    x: 16.0 + 18.0 + 3.0,
                    y: 12.0 + 20.0 + 5.0,
                }),
                kind: MouseKind::Moved,
                mods: KeyMods::NONE,
            },
            [9, 20],
            [80, 24],
            &mut out,
        );
        match out.as_slice() {
            [HostEvent::Pointer(pointer)] => {
                assert_eq!((pointer.column, pointer.row), (2, 1));
                assert_eq!(pointer.sub_cell, Some((3, 5)));
                assert!(!pointer.outside);
            }
            other => panic!("expected pointer event, got {other:?}"),
        }
    }

    #[test]
    fn drag_and_release_outside_window_clamp_to_edge_with_outside_flag() {
        let mut adapter = InputAdapter::default();
        adapter.set_content_origin([10, 10]);
        adapter.set_window_size([120, 120]);
        let mut out = Vec::new();

        // Press inside the grid.
        adapter.translate(
            &Input::Pointer {
                position: Some(Pointer { x: 25.0, y: 35.0 }),
                kind: MouseKind::Down(MouseButton::Left),
                mods: KeyMods::NONE,
            },
            [10, 20],
            [10, 5],
            &mut out,
        );
        out.clear();

        // Drag inside the top/left window padding stays outside=false.
        adapter.translate(
            &Input::Pointer {
                position: Some(Pointer { x: 4.0, y: 4.0 }),
                kind: MouseKind::Drag(MouseButton::Left),
                mods: KeyMods::NONE,
            },
            [10, 20],
            [10, 5],
            &mut out,
        );
        assert!(matches!(
            out.as_slice(),
            [HostEvent::Pointer(HostPointer {
                kind: HostPointerKind::Drag(MouseButton::Left),
                column: 0,
                row: 0,
                outside: false,
                ..
            })]
        ));
        out.clear();

        // Drag genuinely outside the OS window sets outside=true and clamps to nearest edge.
        adapter.translate(
            &Input::Pointer {
                position: Some(Pointer { x: 150.0, y: 35.0 }),
                kind: MouseKind::Drag(MouseButton::Left),
                mods: KeyMods::NONE,
            },
            [10, 20],
            [10, 5],
            &mut out,
        );
        assert!(matches!(
            out.as_slice(),
            [HostEvent::Pointer(HostPointer {
                kind: HostPointerKind::Drag(MouseButton::Left),
                column: 9,
                row: 1,
                outside: true,
                ..
            })]
        ));
        out.clear();

        // Release outside the window also delivers outside=true.
        adapter.translate(
            &Input::Pointer {
                position: Some(Pointer { x: 150.0, y: 35.0 }),
                kind: MouseKind::Up(MouseButton::Left),
                mods: KeyMods::NONE,
            },
            [10, 20],
            [10, 5],
            &mut out,
        );
        assert!(matches!(
            out.as_slice(),
            [HostEvent::Pointer(HostPointer {
                kind: HostPointerKind::Up(MouseButton::Left),
                column: 9,
                row: 1,
                outside: true,
                ..
            })]
        ));
    }

    /// Native key reports replayed through the window's translation, this adapter and tui-lipan,
    /// into an `Input` and into a pane.
    mod key_fixtures {
        use std::cell::RefCell;
        use std::rc::Rc;

        use tui_lipan::host::{HostProfile, HostedApp, PixelSize, PresentOutcome, Wait};
        use tui_lipan::{
            App, Callback, Component, Context, Element, Input as TextInput, InputEvent, Terminal,
            TerminalInputEvent, TerminalScreen, TerminalScreenHandle, Update,
        };
        use tui_lipan_desktop_window::{InputTranslator, RecordedInput};

        use super::*;

        fn host_events(fixture: &str) -> Vec<HostEvent> {
            translate_reports(fixture, InputTranslator::default())
        }

        fn translate_reports(fixture: &str, mut translator: InputTranslator) -> Vec<HostEvent> {
            let mut adapter = InputAdapter::default();
            let mut out = Vec::new();
            for line in fixture.lines() {
                let recorded: RecordedInput = serde_json::from_str(line).expect("recorded input");
                if let Some(input) = translator.replay(&recorded) {
                    adapter.translate(&input, [10, 20], [40, 4], &mut out);
                }
            }
            out
        }

        type View = Rc<dyn Fn(&Context<Shown>) -> Element>;

        /// A view of what the test shows, whose messages are the text an `Input` holds.
        struct Shown(View);

        impl Component for Shown {
            type Message = String;
            type Properties = ();
            type State = String;

            fn create_state(&self, (): &()) -> String {
                String::new()
            }

            fn update(&mut self, value: String, ctx: &mut Context<Self>) -> Update {
                ctx.state = value;
                Update::full()
            }

            fn view(&self, ctx: &Context<Self>) -> Element {
                (self.0)(ctx)
            }
        }

        fn run(events: Vec<HostEvent>, view: impl Fn(&Context<Shown>) -> Element + 'static) {
            let mut app = HostedApp::new(
                App::new().focus_policy(tui_lipan::FocusPolicy::Auto),
                Shown(Rc::new(view)),
                (),
                HostProfile::new(
                    40,
                    4,
                    PixelSize {
                        width: 10,
                        height: 20,
                    },
                ),
                (),
            )
            .expect("app");
            for event in std::iter::once(None).chain(events.into_iter().map(Some)) {
                if let Some(event) = event {
                    app.dispatch(event);
                }
                while app.advance().expect("advance") == Wait::Now {
                    if let Some(frame) = app.frame().expect("frame") {
                        let generation = frame.generation;
                        app.presented(generation, PresentOutcome::Presented);
                    }
                }
            }
        }

        /// What typing the fixture into an `Input` leaves in it.
        fn typed(fixture: &str) -> String {
            let value = Rc::new(RefCell::new(String::new()));
            let seen = value.clone();
            run(host_events(fixture), move |ctx| {
                seen.borrow_mut().clone_from(&ctx.state);
                TextInput::new(ctx.state.clone())
                    .on_change(
                        ctx.link()
                            .callback(|event: InputEvent| event.value.to_string()),
                    )
                    .into()
            });
            value.take()
        }

        /// The bytes a pane's program gets for the fixture, under `modes` it sent first.
        fn sent(fixture: &str, modes: &str) -> String {
            pane_bytes(host_events(fixture), modes)
        }

        fn pane_bytes(events: Vec<HostEvent>, modes: &str) -> String {
            let screen = Rc::new(RefCell::new(TerminalScreen::new(4, 40, 10)));
            screen.borrow_mut().process_bytes(modes.as_bytes());
            let bytes = Rc::new(RefCell::new(String::new()));
            let log = bytes.clone();
            run(events, move |_| {
                let log = log.clone();
                Terminal::new()
                    .screen(TerminalScreenHandle::new(screen.clone()))
                    .on_input(Callback::new(move |input: TerminalInputEvent| {
                        log.borrow_mut()
                            .push_str(&input.bytes.escape_ascii().to_string());
                    }))
                    .into()
            });
            bytes.take()
        }

        #[test]
        fn macos_option_composition_reaches_the_pane_as_utf8() {
            // The Polish Pro Option+A report, with both its press and release.
            let reports = r#"{"Modifiers":{"state":{"shift_key":false,"control_key":false,"alt_key":true,"super_key":false},"sides":[[false,false],[false,false],[true,false],[false,false]]}}
{"Key":{"physical_key":{"Code":"KeyA"},"logical_key":{"Character":"ą"},"text":"ą","location":"Standard","state":"Pressed","repeat":false,"key_without_modifiers":{"Character":"a"}}}
{"Key":{"physical_key":{"Code":"KeyA"},"logical_key":{"Character":"ą"},"text":null,"location":"Standard","state":"Released","repeat":false,"key_without_modifiers":{"Character":"a"}}}"#;
            let translator =
                InputTranslator::with_macos_option_as_alt(crate::MacosOptionAsAlt::None);
            assert_eq!(
                pane_bytes(translate_reports(reports, translator), ""),
                r"\xc4\x85"
            );
        }

        const US: &str = include_str!("../tests/fixtures/keys/linux-wayland-us.jsonl");
        const PL: &str = include_str!("../tests/fixtures/keys/linux-wayland-pl.jsonl");
        const DE: &str = include_str!("../tests/fixtures/keys/linux-wayland-de.jsonl");
        const FR: &str = include_str!("../tests/fixtures/keys/linux-wayland-fr.jsonl");
        const RU: &str = include_str!("../tests/fixtures/keys/linux-wayland-ru.jsonl");
        /// Windows `SendInput`: A, 1, Enter, Numpad 4 as Left, and Tab.
        const WINDOWS: &str = include_str!("../tests/fixtures/keys/windows-basic.jsonl");
        /// fcitx5 with Mozc: にほん composed, converted to 日本 and committed.
        const JA: &str = include_str!("../tests/fixtures/keys/linux-wayland-ja-mozc.jsonl");

        /// Text, `AltGr`, dead keys, shortcuts and an input method's commit, typed into an `Input`.
        /// Ctrl with the German layout's Z key is undo, which takes back what was typed.
        #[test]
        fn layouts_type_what_they_show() {
            assert_eq!(typed(US), "aA!Aaaaaa5");
            assert_eq!(typed(PL), "ąłĄz");
            assert_eq!(typed(DE), "");
            assert_eq!(typed(FR), "&1aq@");
            assert_eq!(typed(RU), "фФж");
            assert_eq!(typed(JA), "日本");
            assert_eq!(typed(WINDOWS), "a1");
        }

        /// What a pane's program gets with no keyboard modes, and with the Kitty protocol's
        /// disambiguation, event types and all keys as escapes. Ctrl on a non-Latin layout takes
        /// the US key's control code; releases come only for presses the program got. What an input
        /// method composes reaches the program only once committed.
        #[test]
        fn layouts_reach_a_pane_in_the_encoding_it_asked_for() {
            assert_eq!(sent(US, ""), r"aA\x03\x1bx!\r5\r\x1b[DAaaaaa");
            assert_eq!(sent(PL, ""), r"\xc4\x85\xc5\x82\xc4\x84z\x03");
            assert_eq!(sent(DE, ""), r"\xc3\xa9\xc3\xa2@zy\x1a");
            assert_eq!(sent(FR, ""), r"&1aq@\x01");
            assert_eq!(sent(RU, ""), r"\xd1\x84\xd0\xa4\x03\xd0\xb6");
            assert_eq!(sent(WINDOWS, ""), r"a1\r\x1b[D");
            assert_eq!(
                sent(JA, ""),
                r"\xe6\x97\xa5\xe6\x9c\xac",
                "the commit, never the preedit"
            );
            assert_eq!(
                sent(US, "\x1b[>11u"),
                concat!(
                    r"\x1b[97u\x1b[97;1:3u",
                    r"\x1b[57441;2u\x1b[97;2u\x1b[97;2:3u\x1b[57441;1:3u",
                    r"\x1b[57442;5u\x1b[99;5u\x1b[99;5:3u\x1b[57442;1:3u",
                    r"\x1b[57443;3u\x1b[120;3u\x1b[120;3:3u\x1b[57443;1:3u",
                    r"\x1b[57441;2u\x1b[49;2u\x1b[49;2:3u\x1b[57441;1:3u",
                    r"\x1b[13u\x1b[13;1:3u",
                    r"\x1b[57441;2u\x1b[57441;1:3u",
                    r"\x1b[57441;2u\x1b[57441;1:3u",
                    r"\x1b[57449;3u\x1b[57449;1:3u",
                    r"\x1b[57360u\x1b[57360;1:3u\x1b[57404;129u\x1b[57404;129:3u",
                    r"\x1b[57414u\x1b[57414;1:3u\x1b[57360u\x1b[57360;1:3u",
                    r"\x1b[57427u\x1b[57427;1:3u\x1b[D\x1b[1;1:3D",
                    r"\x1b[57358u\x1b[57358;1:3u\x1b[97;65u\x1b[97;1:3u",
                    r"\x1b[57358u\x1b[57358;1:3u",
                    r"\x1b[97u\x1b[97;1:2u\x1b[97;1:2u\x1b[97;1:2u\x1b[97;1:2u\x1b[97;1:3u",
                )
            );
            assert_eq!(
                sent(DE, "\x1b[>11u"),
                concat!(
                    r"\x1b[101u\x1b[101;1:3u\x1b[97u\x1b[97;1:3u",
                    r"\x1b[57453u\x1b[113u\x1b[113;1:3u\x1b[57453;1:3u",
                    r"\x1b[122u\x1b[122;1:3u\x1b[121u\x1b[121;1:3u",
                    r"\x1b[57442;5u\x1b[122;5u\x1b[122;5:3u\x1b[57442;1:3u",
                )
            );
        }
    }
}
