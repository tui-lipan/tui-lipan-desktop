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

use crate::input::Pointer;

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
    pub(crate) fn command(
        &mut self,
        window: HostWindowId,
        command: TaggedCommand,
        backend: &mut dyn Backend,
    ) {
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
            ProgramCommand::AcceptDrops { .. } => {
                state.accepting = true;
                state.client_id = command.client_id;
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
            // Dragging out of a window is not implemented yet.
            ProgramCommand::Offer { .. } | ProgramCommand::StartDrag => {
                self.emit(
                    window,
                    TerminalEvent::DragFailed(DndError::new(ErrorCode::PermissionDenied)),
                    None,
                );
            }
            // A local drop has no remote entries or directory handles to free, and dragging out
            // is not offered until it is implemented.
            _ => {}
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq)]
    enum Call {
        Answer(DropOperation, Option<String>),
        Read(u32, String),
        Finish(DropOperation, bool),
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
        core.command(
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
        core.command(
            WINDOW,
            command(ProgramCommand::DropStatus {
                operation: DropOperation::Copy,
                mimes: Some(mimes(&["text/html", "text/plain"])),
            }),
            &mut native,
        );
        core.drop(&mut native);
        core.command(
            WINDOW,
            command(ProgramCommand::RequestData(DataTarget::Mime { index: 1 })),
            &mut native,
        );
        core.data(7, 1, Chunk::Bytes(b"hi".to_vec()), &mut native);
        core.data(7, 1, Chunk::End, &mut native);
        core.command(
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
        core.command(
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
        core.command(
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
        core.data(
            7,
            2,
            Chunk::Bytes(b"file:///tmp/a%20b\r\n".to_vec()),
            &mut native,
        );
        core.data(7, 2, Chunk::End, &mut native);

        assert_eq!(native.0[1], Call::Read(2, URI_LIST.into()));
        assert_eq!(native.0[2], Call::Finish(DropOperation::Copy, true));
        let heard = core.take();
        assert_eq!(heard, [(WINDOW, DndInput::Files(vec!["/tmp/a b".into()]))]);
    }
}
