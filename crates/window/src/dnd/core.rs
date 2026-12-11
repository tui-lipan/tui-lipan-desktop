//! The terminal's side of the drag-and-drop protocol for each window, independent of the platform.
//!
//! The core turns what the platform reports (a drag entered a window, moved, left, was dropped,
//! data arrived) into [`TerminalEvent`]s, and the app's [`ProgramCommand`]s into calls on a
//! [`Backend`] that does the native work.

use std::collections::HashMap;
use std::sync::Arc;

use tui_lipan::dnd::{
    DataTarget, DndError, DragPosition, DropOperation, DropOperations, ErrorCode, ProgramCommand,
    TaggedCommand, TaggedEvent, TerminalEvent, URI_LIST, file_uri_path, parse_uri_list,
};
use tui_lipan::host::HostWindowId;

use super::drag::{Image, Source, SourceReport};
use crate::input::Pointer;

/// How far a held button moves, in physical pixels, before it is a drag gesture.
const GESTURE_DISTANCE: f64 = 6.0;

/// A platform's handle on a drop in progress.
pub(crate) type OfferId = u64;

/// The native work behind a drop.
pub(crate) trait Backend {
    /// Tell the drag's source what the window would do with it, and which type it would take.
    fn answer(&mut self, offer: OfferId, operation: DropOperation, mime: Option<&str>);
    /// Start reading `mime` from the drop. The bytes arrive through [`Core::data`] with `index`.
    fn read(&mut self, offer: OfferId, index: u32, mime: &str) -> Result<(), DndError>;
    /// The drop is over: `operation` is what the window did, [`DropOperation::None`] if nothing.
    fn finish(&mut self, offer: OfferId, operation: DropOperation, dropped: bool);
    /// Start the drag `source` offers out of its window, which holds the pointer, showing its
    /// first image beside it.
    fn start_drag(&mut self, source: &Source) -> Result<(), DndError>;
    /// Show another image during the drag, or none.
    fn show_image(&mut self, image: Option<&Image>);
    /// End the drag under way.
    fn cancel_drag(&mut self);
    /// `window` accepts drops, with these extra types. Platforms that deliver only the types a
    /// window registered beforehand register them here.
    fn accept(&mut self, _window: HostWindowId, _mimes: &[Arc<str>]) {}
}

/// The pointer in a window, as far as drag gestures go.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum PointerReport {
    Moved(Pointer),
    Pressed,
    Released,
}

/// A button held in a window, where it went down, and whether the app has heard of the gesture.
struct Held {
    window: HostWindowId,
    origin: Pointer,
    gestured: bool,
}

/// Part of the data read for a drop.
#[derive(Debug)]
pub(crate) enum Chunk {
    Bytes(Vec<u8>),
    End,
    Failed(DndError),
}

/// What a window hears from the core.
#[derive(Clone, Debug, PartialEq)]
pub enum DndInput {
    /// A protocol event. `position`, in physical pixels within the window, is set for events
    /// that have one; the window turns it into cells.
    Event {
        /// The event, with its position still unset.
        event: TaggedEvent,
        /// Where the pointer is.
        position: Option<Pointer>,
    },
    /// Files dropped on a window that does not take part in the protocol.
    Files(Vec<std::path::PathBuf>),
}

#[derive(Default)]
struct WindowState {
    accepting: bool,
    offering: bool,
    client_id: Option<u32>,
}

struct Drop {
    window: HostWindowId,
    offer: OfferId,
    mimes: Vec<Arc<str>>,
    operations: DropOperations,
    position: Pointer,
    /// What the app said it would do, and the type it would take.
    status: (DropOperation, Option<Arc<str>>),
    dropped: bool,
    /// The window does not take part in the protocol; files are read for it as a plain drop.
    plain: Option<Vec<u8>>,
}

/// The protocol state of every window.
#[derive(Default)]
pub(crate) struct Core {
    windows: HashMap<HostWindowId, WindowState>,
    drop: Option<Drop>,
    /// Where the pointer last was in each window.
    pointers: HashMap<HostWindowId, Pointer>,
    held: Option<Held>,
    source: Option<Source>,
    out: Vec<(HostWindowId, DndInput)>,
}

impl Core {
    /// What the windows heard since the last call.
    pub(crate) fn take(&mut self) -> Vec<(HostWindowId, DndInput)> {
        std::mem::take(&mut self.out)
    }

    /// Forget a closed window, giving up any drop over it.
    pub(crate) fn close(&mut self, window: HostWindowId, backend: &mut dyn Backend) {
        self.windows.remove(&window);
        self.pointers.remove(&window);
        self.held.take_if(|held| held.window == window);
        if let Some(source) = self.source.take_if(|source| source.window == window)
            && source.started
        {
            backend.cancel_drag();
        }
        if let Some(drop) = self.drop.take_if(|drop| drop.window == window) {
            backend.finish(drop.offer, DropOperation::None, drop.dropped);
        }
    }

    fn emit(&mut self, window: HostWindowId, event: TerminalEvent, position: Option<Pointer>) {
        let client_id = self.windows.get(&window).and_then(|state| state.client_id);
        self.out.push((
            window,
            DndInput::Event {
                event: TaggedEvent { client_id, event },
                position,
            },
        ));
    }

    /// The app in `window` sent `command`.
    ///
    /// Returns whether windows now have something to hear and had nothing before. Apps send
    /// commands after the loop has drained this core, so the caller must wake the loop then, or
    /// a reply such as `Supported` waits for an unrelated event.
    #[must_use]
    pub(crate) fn command(
        &mut self,
        window: HostWindowId,
        command: TaggedCommand,
        backend: &mut dyn Backend,
    ) -> bool {
        let idle = self.out.is_empty();
        self.apply(window, command, backend);
        idle && !self.out.is_empty()
    }

    fn apply(&mut self, window: HostWindowId, command: TaggedCommand, backend: &mut dyn Backend) {
        let state = self.windows.entry(window).or_default();
        match command.command {
            ProgramCommand::Query => {
                state.client_id = command.client_id;
                self.emit(
                    window,
                    TerminalEvent::Supported {
                        options: Vec::new(),
                    },
                    None,
                );
            }
            ProgramCommand::AcceptDrops { mimes } => {
                state.accepting = true;
                state.client_id = command.client_id;
                backend.accept(window, &mimes);
            }
            ProgramCommand::StopAcceptingDrops => {
                state.accepting = false;
                if let Some(drop) = self.drop.as_ref().filter(|drop| drop.window == window)
                    && !drop.dropped
                {
                    backend.answer(drop.offer, DropOperation::None, None);
                }
            }
            ProgramCommand::DropStatus { operation, mimes } => {
                let Some(drop) = self.drop.as_mut().filter(|drop| drop.window == window) else {
                    return;
                };
                if let Some(wanted) = mimes {
                    drop.status.1 = wanted.into_iter().find(|mime| drop.mimes.contains(mime));
                }
                drop.status.0 = if drop.status.1.is_some() {
                    allowed(operation, drop.operations)
                } else {
                    DropOperation::None
                };
                if !drop.dropped {
                    backend.answer(drop.offer, drop.status.0, drop.status.1.as_deref());
                }
            }
            ProgramCommand::RequestData(target) => self.request(window, target, backend),
            ProgramCommand::FinishDrop { operation } => {
                if let Some(drop) = self.drop.take_if(|drop| drop.window == window) {
                    backend.finish(drop.offer, operation, drop.dropped);
                }
            }
            ProgramCommand::OfferDrags { .. } => {
                state.offering = true;
                state.client_id = command.client_id;
            }
            ProgramCommand::StopOfferingDrags => state.offering = false,
            command => self.drag_command(window, command, backend),
        }
    }

    /// A command about dragging out of `window`.
    fn drag_command(
        &mut self,
        window: HostWindowId,
        command: ProgramCommand,
        backend: &mut dyn Backend,
    ) {
        let holds = self.held.as_ref().is_some_and(|held| held.window == window);
        let source = self
            .source
            .as_mut()
            .filter(|source| source.window == window);
        match command {
            ProgramCommand::Offer { operations, mimes } => {
                if self.source.as_ref().is_some_and(|source| source.started) || !holds {
                    // Only a held button starts a drag, and only one at a time.
                    self.drag_failed(window, ErrorCode::PermissionDenied);
                    return;
                }
                self.source = Some(Source::new(window, operations, mimes));
            }
            ProgramCommand::PresentData {
                mime_index,
                bytes,
                end,
            } => {
                let Some(source) = source.filter(|source| !source.started) else {
                    return;
                };
                if let Err(error) = source.present_data(mime_index, &bytes, end) {
                    self.source = None;
                    self.emit(window, TerminalEvent::DragFailed(error), None);
                }
            }
            ProgramCommand::PresentImage {
                image,
                format,
                width,
                height,
                bytes,
                end,
                ..
            } => {
                if let Some(source) = source {
                    source.present_image(image, format, (width, height), &bytes, end);
                }
            }
            ProgramCommand::ChangeImage { index } => {
                if let Some(source) = source.filter(|source| source.started) {
                    backend.show_image(source.image(index as usize));
                }
            }
            ProgramCommand::StartDrag => {
                let Some(source) = source.filter(|source| !source.started && holds) else {
                    self.drag_failed(window, ErrorCode::PermissionDenied);
                    return;
                };
                let started = backend.start_drag(source);
                match started {
                    Ok(()) => {
                        source.started = true;
                        // The platform holds the pointer now; the press ends without a release.
                        self.held = None;
                        self.emit(window, TerminalEvent::DragStarted, None);
                    }
                    Err(error) => {
                        self.source = None;
                        self.emit(window, TerminalEvent::DragFailed(error), None);
                    }
                }
            }
            ProgramCommand::DragData {
                mime_index,
                bytes,
                end,
            } => {
                if let Some(source) = source {
                    source.answer(mime_index, bytes, end);
                }
            }
            ProgramCommand::DragDataError { mime_index, .. } => {
                if let Some(source) = source {
                    source.refuse(mime_index);
                }
            }
            ProgramCommand::CancelDrag | ProgramCommand::DragError(_) => {
                let Some(source) = self.source.take_if(|source| source.window == window) else {
                    return;
                };
                if source.started {
                    backend.cancel_drag();
                    self.emit(window, canceled(), None);
                }
            }
            // A local drop has no remote entries or directory handles to free.
            _ => {}
        }
    }

    fn drag_failed(&mut self, window: HostWindowId, code: ErrorCode) {
        self.emit(window, TerminalEvent::DragFailed(DndError::new(code)), None);
    }

    /// The user pressed Esc. A drag out under way ends as canceled; whether there was one.
    pub(crate) fn escape(&mut self, backend: &mut dyn Backend) -> bool {
        let Some(source) = self.source.take_if(|source| source.started) else {
            return false;
        };
        backend.cancel_drag();
        self.emit(source.window, canceled(), None);
        true
    }

    /// The pointer moved, or its primary button went down or up, in `window`.
    pub(crate) fn pointer(&mut self, window: HostWindowId, report: PointerReport) {
        match report {
            PointerReport::Moved(position) => {
                self.pointers.insert(window, position);
                let Some(held) = self.held.as_mut().filter(|held| held.window == window) else {
                    return;
                };
                let moved = (position.x - held.origin.x).hypot(position.y - held.origin.y);
                let offering = self
                    .windows
                    .get(&window)
                    .is_some_and(|state| state.offering);
                if held.gestured || moved < GESTURE_DISTANCE || !offering {
                    return;
                }
                held.gestured = true;
                let origin = held.origin;
                self.emit(
                    window,
                    TerminalEvent::DragGesture {
                        position: DragPosition::default(),
                    },
                    Some(origin),
                );
            }
            PointerReport::Pressed => {
                let origin = self
                    .pointers
                    .get(&window)
                    .copied()
                    .unwrap_or(Pointer { x: 0.0, y: 0.0 });
                self.held = Some(Held {
                    window,
                    origin,
                    gestured: false,
                });
            }
            PointerReport::Released => {
                self.held = None;
                // An offer never started is withdrawn with the press that allowed it.
                self.source.take_if(|source| !source.started);
            }
        }
    }

    /// What the native drag out of a window reported.
    pub(crate) fn source_report(&mut self, report: SourceReport, backend: &mut dyn Backend) {
        let Some(source) = self.source.as_mut().filter(|source| source.started) else {
            return;
        };
        let window = source.window;
        let event = match report {
            SourceReport::Accepted(mime) => {
                let Some(mime_index) = mime.as_deref().and_then(|mime| source.index_of(mime))
                else {
                    return;
                };
                TerminalEvent::DragAccepted { mime_index }
            }
            SourceReport::Action(operation) => TerminalEvent::DragActionChanged { operation },
            SourceReport::Send { mime, sink } => {
                let Some(mime_index) = source.index_of(&mime) else {
                    // Not on offer: the sink closes unwritten.
                    return;
                };
                if source.send(mime_index, sink) {
                    return;
                }
                TerminalEvent::DragDataRequested { mime_index }
            }
            SourceReport::Dropped => TerminalEvent::DragDropped,
            SourceReport::Finished | SourceReport::Cancelled | SourceReport::Refused => {
                self.source = None;
                backend.cancel_drag();
                match report {
                    SourceReport::Cancelled => canceled(),
                    SourceReport::Refused => TerminalEvent::DragFinished {
                        canceled: false,
                        operation: Some(DropOperation::None),
                    },
                    _ => TerminalEvent::DragFinished {
                        canceled: false,
                        operation: None,
                    },
                }
            }
        };
        self.emit(window, event, None);
    }

    fn request(&mut self, window: HostWindowId, target: DataTarget, backend: &mut dyn Backend) {
        let Some(drop) = self
            .drop
            .as_ref()
            .filter(|drop| drop.window == window && drop.dropped)
        else {
            // Before a drop: refused, and the drop goes on.
            self.emit(
                window,
                TerminalEvent::DataError {
                    target: Some(target),
                    error: DndError::new(ErrorCode::PermissionDenied),
                },
                None,
            );
            return;
        };
        let DataTarget::Mime { index } = target else {
            // Entries and directories are for drops from another machine, and this one is local.
            self.emit(
                window,
                TerminalEvent::DataError {
                    target: Some(target),
                    error: DndError::new(ErrorCode::Invalid),
                },
                None,
            );
            return;
        };
        let mime = (index as usize)
            .checked_sub(1)
            .and_then(|at| drop.mimes.get(at))
            .cloned();
        let result = match mime {
            Some(mime) => backend.read(drop.offer, index, &mime),
            None => Err(DndError::new(ErrorCode::NotFound)),
        };
        if let Err(error) = result {
            self.fail(window, Some(target), error, backend);
        }
    }

    /// An error ends the drop, as the protocol says.
    fn fail(
        &mut self,
        window: HostWindowId,
        target: Option<DataTarget>,
        error: DndError,
        backend: &mut dyn Backend,
    ) {
        if let Some(drop) = self.drop.take_if(|drop| drop.window == window) {
            backend.finish(drop.offer, DropOperation::None, drop.dropped);
        }
        self.emit(window, TerminalEvent::DataError { target, error }, None);
    }

    /// A drag entered `window` at `position`.
    pub(crate) fn enter(
        &mut self,
        window: HostWindowId,
        offer: OfferId,
        position: Pointer,
        operations: DropOperations,
        mimes: Vec<Arc<str>>,
        backend: &mut dyn Backend,
    ) {
        // A drop the app never finished is given up when the next drag arrives.
        if let Some(stale) = self.drop.take() {
            backend.finish(stale.offer, DropOperation::None, stale.dropped);
        }
        let accepting = self
            .windows
            .get(&window)
            .is_some_and(|state| state.accepting);
        let plain = (!accepting && mimes.iter().any(|mime| &**mime == URI_LIST)).then(Vec::new);
        if plain.is_some() {
            backend.answer(
                offer,
                allowed(DropOperation::Copy, operations),
                Some(URI_LIST),
            );
        } else {
            // Not accepted until the app answers.
            backend.answer(offer, DropOperation::None, None);
        }
        self.drop = Some(Drop {
            window,
            offer,
            mimes: mimes.clone(),
            operations,
            position,
            status: (DropOperation::None, None),
            dropped: false,
            plain,
        });
        if accepting {
            self.emit(
                window,
                TerminalEvent::DragOver {
                    position: DragPosition::default(),
                    operations,
                    mimes: Some(mimes),
                },
                Some(position),
            );
        }
    }

    /// The drag moved, or the source changed what it allows.
    pub(crate) fn motion(&mut self, position: Pointer, operations: Option<DropOperations>) {
        let Some(drop) = self.drop.as_mut().filter(|drop| !drop.dropped) else {
            return;
        };
        drop.position = position;
        if let Some(operations) = operations {
            drop.operations = operations;
        }
        if drop.plain.is_none() {
            let (window, operations) = (drop.window, drop.operations);
            self.emit(
                window,
                TerminalEvent::DragOver {
                    position: DragPosition::default(),
                    operations,
                    mimes: None,
                },
                Some(position),
            );
        }
    }

    /// The source changed what it allows.
    #[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
    pub(crate) fn actions(&mut self, operations: DropOperations) {
        if let Some(position) = self
            .drop
            .as_ref()
            .filter(|drop| !drop.dropped)
            .map(|drop| drop.position)
        {
            self.motion(position, Some(operations));
        }
    }

    /// The drag left the window it was over without dropping.
    pub(crate) fn leave(&mut self, backend: &mut dyn Backend) {
        let Some(drop) = self.drop.take_if(|drop| !drop.dropped) else {
            return;
        };
        backend.finish(drop.offer, DropOperation::None, false);
        if drop.plain.is_none() {
            self.emit(drop.window, TerminalEvent::DragLeave, None);
        }
    }

    /// The user dropped.
    pub(crate) fn drop(&mut self, backend: &mut dyn Backend) {
        let Some(drop) = self.drop.as_mut().filter(|drop| !drop.dropped) else {
            return;
        };
        drop.dropped = true;
        let (window, offer, position) = (drop.window, drop.offer, drop.position);
        if drop.plain.is_some() {
            let index = drop
                .mimes
                .iter()
                .position(|mime| &**mime == URI_LIST)
                .and_then(|at| u32::try_from(at + 1).ok());
            let read = index.map_or(Err(DndError::new(ErrorCode::NotFound)), |index| {
                backend.read(offer, index, URI_LIST)
            });
            if read.is_err()
                && let Some(drop) = self.drop.take()
            {
                backend.finish(drop.offer, DropOperation::None, true);
            }
            return;
        }
        let event = TerminalEvent::Drop {
            position: DragPosition::default(),
            operations: drop.operations,
            mimes: drop.mimes.clone(),
        };
        self.emit(window, event, Some(position));
    }

    /// Data read for the drop `offer`, for the type at one-based `index`.
    pub(crate) fn data(
        &mut self,
        offer: OfferId,
        index: u32,
        chunk: Chunk,
        backend: &mut dyn Backend,
    ) {
        let Some(drop) = self.drop.as_mut().filter(|drop| drop.offer == offer) else {
            return;
        };
        let window = drop.window;
        if let Some(list) = drop.plain.as_mut() {
            let files = match chunk {
                Chunk::Bytes(bytes) => {
                    list.extend_from_slice(&bytes);
                    return;
                }
                Chunk::End => Some(
                    parse_uri_list(list)
                        .iter()
                        .filter_map(|uri| file_uri_path(uri))
                        .collect::<Vec<_>>(),
                ),
                Chunk::Failed(_) => None,
            };
            let operation = if files.is_some() {
                DropOperation::Copy
            } else {
                DropOperation::None
            };
            if let Some(drop) = self.drop.take() {
                backend.finish(drop.offer, operation, true);
            }
            if let Some(files) = files.filter(|files| !files.is_empty()) {
                self.out.push((window, DndInput::Files(files)));
            }
            return;
        }
        let target = DataTarget::Mime { index };
        match chunk {
            Chunk::Bytes(bytes) => self.emit(window, data_event(target, bytes, false), None),
            Chunk::End => self.emit(window, data_event(target, Vec::new(), true), None),
            Chunk::Failed(error) => self.fail(window, Some(target), error, backend),
        }
    }
}

fn data_event(target: DataTarget, bytes: Vec<u8>, end: bool) -> TerminalEvent {
    TerminalEvent::Data {
        target,
        kind: None,
        remote: false,
        bytes,
        end,
    }
}

/// `wanted`, if the source allows it.
fn allowed(wanted: DropOperation, operations: DropOperations) -> DropOperation {
    match wanted {
        DropOperation::Copy if operations.copy => DropOperation::Copy,
        DropOperation::Move if operations.move_ => DropOperation::Move,
        _ => DropOperation::None,
    }
}

/// The drag ended because the user or the app canceled it.
fn canceled() -> TerminalEvent {
    TerminalEvent::DragFinished {
        canceled: true,
        operation: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq)]
    enum Call {
        Answer(DropOperation, Option<String>),
        Read(u32, String),
        Finish(DropOperation, bool),
        Start(Vec<String>, Option<(u32, u32)>),
        Cancel,
    }

    #[derive(Default)]
    struct Recorder(Vec<Call>);

    impl Backend for Recorder {
        fn answer(&mut self, _: OfferId, operation: DropOperation, mime: Option<&str>) {
            self.0
                .push(Call::Answer(operation, mime.map(str::to_owned)));
        }

        fn read(&mut self, _: OfferId, index: u32, mime: &str) -> Result<(), DndError> {
            self.0.push(Call::Read(index, mime.to_owned()));
            Ok(())
        }

        fn finish(&mut self, _: OfferId, operation: DropOperation, dropped: bool) {
            self.0.push(Call::Finish(operation, dropped));
        }

        fn start_drag(&mut self, source: &Source) -> Result<(), DndError> {
            let mimes = source.mimes.iter().map(ToString::to_string).collect();
            let size = source.image(0).map(|image| (image.width, image.height));
            self.0.push(Call::Start(mimes, size));
            Ok(())
        }

        fn show_image(&mut self, _: Option<&Image>) {}

        fn cancel_drag(&mut self) {
            self.0.push(Call::Cancel);
        }
    }

    const WINDOW: HostWindowId = HostWindowId(1);
    const AT: Pointer = Pointer { x: 10.0, y: 20.0 };

    fn command(command: ProgramCommand) -> TaggedCommand {
        TaggedCommand {
            client_id: None,
            command,
        }
    }

    fn mimes(list: &[&str]) -> Vec<Arc<str>> {
        list.iter().map(|&mime| Arc::from(mime)).collect()
    }

    fn events(core: &mut Core) -> Vec<TerminalEvent> {
        core.take()
            .into_iter()
            .filter_map(|(_, input)| match input {
                DndInput::Event { event, .. } => Some(event.event),
                DndInput::Files(_) => None,
            })
            .collect()
    }

    /// A window that accepts drops hears the whole drop, answers with a type the source offers,
    /// and reads that type.
    #[test]
    fn an_accepting_window_answers_drops_and_reads_what_it_asked_for() {
        let (mut core, mut native) = (Core::default(), Recorder::default());
        let _ = core.command(
            WINDOW,
            command(ProgramCommand::AcceptDrops { mimes: Vec::new() }),
            &mut native,
        );
        core.enter(
            WINDOW,
            7,
            AT,
            DropOperations::EITHER,
            mimes(&["text/plain", "image/png"]),
            &mut native,
        );
        let _ = core.command(
            WINDOW,
            command(ProgramCommand::DropStatus {
                operation: DropOperation::Copy,
                mimes: Some(mimes(&["text/html", "text/plain"])),
            }),
            &mut native,
        );
        core.drop(&mut native);
        let _ = core.command(
            WINDOW,
            command(ProgramCommand::RequestData(DataTarget::Mime { index: 1 })),
            &mut native,
        );
        core.data(7, 1, Chunk::Bytes(b"hi".to_vec()), &mut native);
        core.data(7, 1, Chunk::End, &mut native);
        let _ = core.command(
            WINDOW,
            command(ProgramCommand::FinishDrop {
                operation: DropOperation::Copy,
            }),
            &mut native,
        );

        assert_eq!(
            native.0,
            [
                Call::Answer(DropOperation::None, None),
                Call::Answer(DropOperation::Copy, Some("text/plain".into())),
                Call::Read(1, "text/plain".into()),
                Call::Finish(DropOperation::Copy, true),
            ]
        );
        let heard = events(&mut core);
        assert!(matches!(
            heard[0],
            TerminalEvent::DragOver { mimes: Some(_), .. }
        ));
        assert!(matches!(&heard[1], TerminalEvent::Drop { mimes, .. } if mimes.len() == 2));
        assert!(
            matches!(&heard[2], TerminalEvent::Data { bytes, end: false, .. } if bytes == b"hi")
        );
        assert!(matches!(heard[3], TerminalEvent::Data { end: true, .. }));
    }

    /// Asking for data before the drop is refused without ending it.
    #[test]
    fn a_request_before_the_drop_is_refused_and_the_drop_goes_on() {
        let (mut core, mut native) = (Core::default(), Recorder::default());
        let _ = core.command(
            WINDOW,
            command(ProgramCommand::AcceptDrops { mimes: Vec::new() }),
            &mut native,
        );
        core.enter(
            WINDOW,
            7,
            AT,
            DropOperations::COPY,
            mimes(&["text/plain"]),
            &mut native,
        );
        let _ = core.command(
            WINDOW,
            command(ProgramCommand::RequestData(DataTarget::Mime { index: 1 })),
            &mut native,
        );
        core.drop(&mut native);

        let heard = events(&mut core);
        assert!(matches!(
            &heard[1],
            TerminalEvent::DataError { error, .. } if error.code == ErrorCode::PermissionDenied
        ));
        assert!(matches!(heard[2], TerminalEvent::Drop { .. }));
    }

    /// A window outside the protocol still gets files dropped on it.
    #[test]
    fn files_dropped_on_a_window_outside_the_protocol_arrive_as_paths() {
        let (mut core, mut native) = (Core::default(), Recorder::default());
        core.enter(
            WINDOW,
            7,
            AT,
            DropOperations::EITHER,
            mimes(&["text/plain", URI_LIST]),
            &mut native,
        );
        core.drop(&mut native);
        // An absolute path on every platform.
        let path = std::env::temp_dir().join("a b");
        let list = format!("{}\r\n", tui_lipan::dnd::file_uri(&path).unwrap());
        core.data(7, 2, Chunk::Bytes(list.into_bytes()), &mut native);
        core.data(7, 2, Chunk::End, &mut native);

        assert_eq!(native.0[1], Call::Read(2, URI_LIST.into()));
        assert_eq!(native.0[2], Call::Finish(DropOperation::Copy, true));
        let heard = core.take();
        assert_eq!(heard, [(WINDOW, DndInput::Files(vec![path]))]);
    }

    use std::io::Write;
    use std::sync::{Arc as SharedArc, Mutex};

    #[derive(Clone, Default)]
    struct Sink(SharedArc<Mutex<Vec<u8>>>);
    impl Write for Sink {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    fn written(sink: &Sink, expected: &[u8]) -> bool {
        (0..200).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(5));
            *sink.0.lock().unwrap() == expected
        })
    }

    /// A press that moves far enough is a gesture for a window that offers drags. Its drag starts
    /// with the image the app sent, data sent ahead answers a target at once, and other types are
    /// asked of the app and written as it answers.
    #[test]
    fn a_drag_out_starts_from_a_gesture_and_answers_the_target() {
        let (mut core, mut native) = (Core::default(), Recorder::default());
        let _ = core.command(
            WINDOW,
            command(ProgramCommand::OfferDrags { machine_id: None }),
            &mut native,
        );
        core.pointer(WINDOW, PointerReport::Moved(AT));
        core.pointer(WINDOW, PointerReport::Pressed);
        core.pointer(WINDOW, PointerReport::Moved(Pointer { x: 12.0, y: 21.0 }));
        assert!(
            events(&mut core).is_empty(),
            "a small move is not a gesture"
        );
        core.pointer(WINDOW, PointerReport::Moved(Pointer { x: 30.0, y: 20.0 }));
        let heard = core.take();
        assert!(matches!(
            &heard[..],
            [(_, DndInput::Event { event, position: Some(AT) })]
                if matches!(event.event, TerminalEvent::DragGesture { .. })
        ));

        for command_ in [
            ProgramCommand::Offer {
                operations: DropOperations::COPY,
                mimes: mimes(&["text/plain", "application/x-pane"]),
            },
            ProgramCommand::PresentData {
                mime_index: 0,
                bytes: b"hello".to_vec(),
                end: true,
            },
            ProgramCommand::PresentImage {
                image: 1,
                format: tui_lipan::dnd::DragImageFormat::Rgb,
                width: 1,
                height: 1,
                opacity: 1024,
                bytes: vec![1, 2, 3],
                end: true,
            },
            ProgramCommand::StartDrag,
        ] {
            let _ = core.command(WINDOW, command(command_), &mut native);
        }
        assert_eq!(
            native.0,
            [Call::Start(
                vec!["text/plain".into(), "application/x-pane".into()],
                Some((1, 1))
            )]
        );
        assert!(matches!(
            events(&mut core)[..],
            [TerminalEvent::DragStarted]
        ));

        let ahead = Sink::default();
        core.source_report(
            SourceReport::Send {
                mime: "text/plain".into(),
                sink: Box::new(ahead.clone()),
            },
            &mut native,
        );
        assert!(written(&ahead, b"hello"));
        let asked = Sink::default();
        core.source_report(
            SourceReport::Send {
                mime: "application/x-pane".into(),
                sink: Box::new(asked.clone()),
            },
            &mut native,
        );
        assert!(matches!(
            events(&mut core)[..],
            [TerminalEvent::DragDataRequested { mime_index: 1 }]
        ));
        let _ = core.command(
            WINDOW,
            command(ProgramCommand::DragData {
                mime_index: 1,
                bytes: b"pane 7".to_vec(),
                end: true,
            }),
            &mut native,
        );
        assert!(written(&asked, b"pane 7"));

        core.source_report(SourceReport::Finished, &mut native);
        assert_eq!(native.0.last(), Some(&Call::Cancel));
        assert!(matches!(
            events(&mut core)[..],
            [TerminalEvent::DragFinished {
                canceled: false,
                operation: None
            }]
        ));
    }

    /// Esc ends a drag as canceled, and a drop nothing took ends it with nothing done: apps treat
    /// the two differently.
    #[test]
    fn esc_cancels_a_drag_and_a_drop_nothing_took_is_not_a_cancel() {
        let start = |core: &mut Core, native: &mut Recorder| {
            let _ = core.command(
                WINDOW,
                command(ProgramCommand::OfferDrags { machine_id: None }),
                native,
            );
            core.pointer(WINDOW, PointerReport::Moved(AT));
            core.pointer(WINDOW, PointerReport::Pressed);
            core.pointer(WINDOW, PointerReport::Moved(Pointer { x: 30.0, y: 20.0 }));
            for command_ in [
                ProgramCommand::Offer {
                    operations: DropOperations::COPY,
                    mimes: mimes(&["text/plain"]),
                },
                ProgramCommand::StartDrag,
            ] {
                let _ = core.command(WINDOW, command(command_), native);
            }
            core.take();
        };
        let (mut core, mut native) = (Core::default(), Recorder::default());
        assert!(!core.escape(&mut native), "no drag, so the key goes on");

        start(&mut core, &mut native);
        assert!(core.escape(&mut native));
        assert_eq!(native.0.last(), Some(&Call::Cancel));
        assert!(matches!(
            events(&mut core)[..],
            [TerminalEvent::DragFinished {
                canceled: true,
                operation: None
            }]
        ));

        start(&mut core, &mut native);
        core.source_report(SourceReport::Refused, &mut native);
        assert!(matches!(
            events(&mut core)[..],
            [TerminalEvent::DragFinished {
                canceled: false,
                operation: Some(DropOperation::None)
            }]
        ));
    }

    /// Without a held button there is nothing to drag.
    #[test]
    fn an_offer_without_a_held_button_fails() {
        let (mut core, mut native) = (Core::default(), Recorder::default());
        let _ = core.command(
            WINDOW,
            command(ProgramCommand::Offer {
                operations: DropOperations::COPY,
                mimes: mimes(&["text/plain"]),
            }),
            &mut native,
        );
        let _ = core.command(WINDOW, command(ProgramCommand::StartDrag), &mut native);
        assert!(native.0.is_empty());
        assert!(matches!(
            events(&mut core)[..],
            [TerminalEvent::DragFailed(_), TerminalEvent::DragFailed(_)]
        ));
    }

    /// A reply made while the loop was idle asks for a wake, once until the windows hear it:
    /// the app sends commands after the loop drained, and would otherwise wait for another event.
    #[test]
    fn a_reply_to_an_idle_loop_asks_for_one_wake() {
        let (mut core, mut native) = (Core::default(), Recorder::default());
        assert!(core.command(WINDOW, command(ProgramCommand::Query), &mut native));
        assert!(!core.command(WINDOW, command(ProgramCommand::Query), &mut native));
        assert_eq!(events(&mut core).len(), 2);
        let offer = ProgramCommand::Offer {
            operations: DropOperations::COPY,
            mimes: mimes(&["text/plain"]),
        };
        assert!(core.command(WINDOW, command(offer), &mut native));
        assert_eq!(events(&mut core).len(), 1);
        let silent = ProgramCommand::AcceptDrops { mimes: Vec::new() };
        assert!(!core.command(WINDOW, command(silent), &mut native));
    }
}
