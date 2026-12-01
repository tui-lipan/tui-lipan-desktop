use std::borrow::Cow;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::host::Waker;
use crate::services::ServiceError;

/// Default deadline for reading from an external clipboard owner.
pub const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(2);

/// Maximum uncompressed RGBA8 image size exchanged through the clipboard (64 MiB).
pub const MAX_CLIPBOARD_IMAGE_RGBA_BYTES: usize = 64 * 1024 * 1024;

/// Maximum compressed PNG image size exchanged through the clipboard (32 MiB).
pub const MAX_CLIPBOARD_PNG_BYTES: usize = 32 * 1024 * 1024;

/// Maximum image width or height accepted for clipboard images.
const MAX_CLIPBOARD_IMAGE_DIM: u32 = 16_384;

/// Maximum time `Drop` waits for the owner thread to flush and release the OS clipboard.
const DEFAULT_DROP_TIMEOUT: Duration = Duration::from_millis(250);

/// Upper bound on concurrent in-flight read threads so a repeatedly hung peer cannot exhaust threads.
const MAX_STALLED_READS: usize = 8;

/// Which OS clipboard selection to access.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ClipboardSelection {
    /// The standard copy/paste clipboard.
    #[default]
    Clipboard,
    /// The middle-click primary selection (Linux X11 and Wayland only).
    Primary,
}

impl ClipboardSelection {
    const fn service_name(self) -> &'static str {
        match self {
            Self::Clipboard => "clipboard",
            Self::Primary => "primary selection",
        }
    }
}

/// Content kind requested from a clipboard selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ClipboardFormat {
    Text,
    Image,
    /// PNG-encoded image bytes, encoded on the clipboard worker thread rather than the event loop.
    Png,
    Files,
}

/// Tightly packed RGBA8 image payload exchanged with the clipboard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardImage {
    pub width: u32,
    pub height: u32,
    /// Tightly packed RGBA8 bytes (`width * height * 4` bytes).
    pub rgba: Vec<u8>,
}

impl ClipboardImage {
    /// Validates image dimensions, byte length, and size limits before passing to the OS clipboard.
    pub fn validate(&self) -> Result<(), ServiceError> {
        if self.width == 0 || self.height == 0 {
            return Err(ServiceError::InvalidInput {
                service: "clipboard",
                reason: String::from("image dimensions must be non-zero"),
            });
        }
        if self.width > MAX_CLIPBOARD_IMAGE_DIM || self.height > MAX_CLIPBOARD_IMAGE_DIM {
            return Err(ServiceError::InvalidInput {
                service: "clipboard",
                reason: format!(
                    "image dimensions {}x{} exceed maximum {}x{}",
                    self.width, self.height, MAX_CLIPBOARD_IMAGE_DIM, MAX_CLIPBOARD_IMAGE_DIM
                ),
            });
        }
        let expected = usize::try_from(self.width)
            .ok()
            .and_then(|w| {
                usize::try_from(self.height)
                    .ok()
                    .and_then(|h| w.checked_mul(h))
            })
            .and_then(|pixels| pixels.checked_mul(4));
        if expected.is_some_and(|bytes| bytes > MAX_CLIPBOARD_IMAGE_RGBA_BYTES) {
            return Err(ServiceError::InvalidInput {
                service: "clipboard",
                reason: format!(
                    "image size {}x{} exceeds {} byte RGBA limit",
                    self.width, self.height, MAX_CLIPBOARD_IMAGE_RGBA_BYTES
                ),
            });
        }
        if expected != Some(self.rgba.len()) {
            return Err(ServiceError::InvalidInput {
                service: "clipboard",
                reason: format!(
                    "expected {}x{} RGBA8 ({} bytes), got {} bytes",
                    self.width,
                    self.height,
                    expected.map_or_else(|| String::from("overflow"), |n| n.to_string()),
                    self.rgba.len()
                ),
            });
        }
        Ok(())
    }
}

/// Payload read from or written to a clipboard selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardContent {
    Text(String),
    Image(ClipboardImage),
    /// PNG-encoded image bytes, decoded to RGBA8 on the clipboard worker thread on write and
    /// encoded from RGBA8 on the clipboard worker thread on read.
    Png(Vec<u8>),
    Files(Vec<PathBuf>),
}

/// Monotonic identifier correlating a clipboard request with its completion event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ClipboardRequestId(pub u64);

/// Completion payload for an asynchronous clipboard operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardOutcome {
    /// Result of a read request (`Ok(None)` when empty or the requested format is absent).
    Read(Result<Option<ClipboardContent>, ServiceError>),
    /// Result of a write or clear request.
    Write(Result<(), ServiceError>),
}

/// Completed clipboard operation delivered to the application.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardEvent {
    pub id: ClipboardRequestId,
    pub selection: ClipboardSelection,
    pub outcome: ClipboardOutcome,
}

type WakeFn = Arc<dyn Fn() + Send + Sync>;
type DetachedReader =
    fn(ClipboardSelection, ClipboardFormat) -> Result<Option<ClipboardContent>, ServiceError>;

trait ClipboardBackend: Send + 'static {
    fn read(
        &mut self,
        selection: ClipboardSelection,
        format: ClipboardFormat,
    ) -> Result<Option<ClipboardContent>, ServiceError>;

    fn write(
        &mut self,
        selection: ClipboardSelection,
        content: ClipboardContent,
    ) -> Result<(), ServiceError>;

    fn clear(&mut self, selection: ClipboardSelection) -> Result<(), ServiceError>;

    /// Whether reads can run on an independent helper thread without racing the owner thread.
    ///
    /// On Wayland (`wayland-data-control`), `arboard` reads open a fresh pipe per request and
    /// have no internal timeout, so isolating reads keeps writes unblocked if a peer stalls.
    fn supports_detached_reads(&self) -> bool {
        false
    }

    fn read_detached(
        selection: ClipboardSelection,
        format: ClipboardFormat,
    ) -> Result<Option<ClipboardContent>, ServiceError>
    where
        Self: Sized,
    {
        let _ = (selection, format);
        Err(ServiceError::Unsupported {
            service: selection.service_name(),
        })
    }
}

enum OwnerCommand {
    Write {
        id: ClipboardRequestId,
        selection: ClipboardSelection,
        content: ClipboardContent,
    },
    Clear {
        id: ClipboardRequestId,
        selection: ClipboardSelection,
    },
    Read {
        selection: ClipboardSelection,
        format: ClipboardFormat,
        reply: mpsc::Sender<Result<Option<ClipboardContent>, ServiceError>>,
    },
    Shutdown,
}

struct ReadGuard(Arc<AtomicUsize>);

impl Drop for ReadGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

struct OwnerDone {
    finished: Mutex<bool>,
    cv: Condvar,
}

impl OwnerDone {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            finished: Mutex::new(false),
            cv: Condvar::new(),
        })
    }

    fn mark_finished(&self) {
        if let Ok(mut done) = self.finished.lock() {
            *done = true;
            self.cv.notify_all();
        }
    }

    fn wait_timeout(&self, timeout: Duration) -> bool {
        let Ok(mut done) = self.finished.lock() else {
            return false;
        };
        let deadline = Instant::now() + timeout;
        while !*done {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let Ok((guard, result)) = self.cv.wait_timeout(done, remaining) else {
                return false;
            };
            done = guard;
            if result.timed_out() && !*done {
                return false;
            }
        }
        true
    }
}

type BackendSpawner = Box<
    dyn FnOnce(mpsc::Sender<ClipboardEvent>, WakeFn, Arc<OwnerDone>) -> Result<RunningOwner, String>
        + Send,
>;

struct RunningOwner {
    commands: mpsc::Sender<OwnerCommand>,
    handle: JoinHandle<()>,
    done: Arc<OwnerDone>,
}

enum OwnerState {
    Idle(Option<BackendSpawner>),
    Running(RunningOwner),
    Closed,
}

/// Non-blocking clipboard and primary-selection service backed by a lazily spawned owner thread.
///
/// No worker thread is created until the first clipboard operation. Operations execute off the
/// event-loop thread and signal completion through the host `Waker`. Reads are bounded by a
/// deadline so a slow or dead peer never blocks the loop or hangs callers.
pub struct ClipboardService {
    next_id: AtomicU64,
    read_timeout: Duration,
    drop_timeout: Duration,
    detached_reads: bool,
    detached_reader: DetachedReader,
    in_flight_reads: Arc<AtomicUsize>,
    owner: Mutex<OwnerState>,
    events_tx: mpsc::Sender<ClipboardEvent>,
    events_rx: Mutex<mpsc::Receiver<ClipboardEvent>>,
    wake: WakeFn,
}

impl ClipboardService {
    /// Creates a clipboard service that wakes the host event loop through `waker`.
    pub fn new(waker: Waker) -> Self {
        Self::with_read_timeout(waker, DEFAULT_READ_TIMEOUT)
    }

    /// Creates a clipboard service with a custom read deadline.
    pub fn with_read_timeout(waker: Waker, read_timeout: Duration) -> Self {
        Self::from_backend(
            ArboardBackend::default(),
            Arc::new(move || {
                waker.wake();
            }),
            read_timeout,
            DEFAULT_DROP_TIMEOUT,
        )
    }

    fn from_backend<B: ClipboardBackend>(
        backend: B,
        wake: WakeFn,
        read_timeout: Duration,
        drop_timeout: Duration,
    ) -> Self {
        let detached_reads = backend.supports_detached_reads();
        let (events_tx, events_rx) = mpsc::channel::<ClipboardEvent>();
        let spawner: BackendSpawner = Box::new(move |owner_events, owner_wake, done| {
            spawn_owner_thread(backend, owner_events, owner_wake, done)
        });

        Self {
            next_id: AtomicU64::new(1),
            read_timeout,
            drop_timeout,
            detached_reads,
            detached_reader: B::read_detached,
            in_flight_reads: Arc::new(AtomicUsize::new(0)),
            owner: Mutex::new(OwnerState::Idle(Some(spawner))),
            events_tx,
            events_rx: Mutex::new(events_rx),
            wake,
        }
    }

    fn send_owner_command(
        &self,
        command: OwnerCommand,
        service: &'static str,
    ) -> Result<(), ServiceError> {
        let mut state = self.owner.lock().map_err(|_| ServiceError::Failed {
            service,
            detail: String::from("clipboard worker state lock poisoned"),
        })?;

        if let OwnerState::Idle(spawner) = &mut *state {
            let Some(spawn) = spawner.take() else {
                *state = OwnerState::Closed;
                return Err(ServiceError::Failed {
                    service,
                    detail: String::from("clipboard worker failed to initialize"),
                });
            };
            let done = OwnerDone::new();
            match spawn(self.events_tx.clone(), Arc::clone(&self.wake), done) {
                Ok(running) => *state = OwnerState::Running(running),
                Err(detail) => {
                    *state = OwnerState::Closed;
                    return Err(ServiceError::Failed { service, detail });
                }
            }
        }

        match &*state {
            OwnerState::Running(running) => {
                running
                    .commands
                    .send(command)
                    .map_err(|_| ServiceError::Failed {
                        service,
                        detail: String::from("clipboard worker is closed"),
                    })
            }
            OwnerState::Idle(_) | OwnerState::Closed => Err(ServiceError::Failed {
                service,
                detail: String::from("clipboard worker is closed"),
            }),
        }
    }

    fn alloc_id(&self) -> ClipboardRequestId {
        ClipboardRequestId(self.next_id.fetch_add(1, Ordering::Relaxed))
    }

    fn emit(&self, event: ClipboardEvent) {
        let _ = self.events_tx.send(event);
        (self.wake)();
    }

    /// Starts an asynchronous read of `format` from `selection`.
    ///
    /// Never blocks the caller. Completes with `ClipboardOutcome::Read` or `ServiceError::TimedOut`
    /// after the configured read deadline.
    pub fn read(
        &self,
        selection: ClipboardSelection,
        format: ClipboardFormat,
    ) -> ClipboardRequestId {
        let id = self.alloc_id();
        match self.begin_read(selection, format) {
            Ok(reply_rx) => self.spawn_read_deadline(id, selection, reply_rx),
            Err(err) => self.emit_read_error(id, selection, err),
        }
        id
    }

    fn begin_read(
        &self,
        selection: ClipboardSelection,
        format: ClipboardFormat,
    ) -> Result<mpsc::Receiver<Result<Option<ClipboardContent>, ServiceError>>, ServiceError> {
        check_selection_supported(selection)?;
        let active = self.in_flight_reads.fetch_add(1, Ordering::AcqRel);
        if active >= MAX_STALLED_READS {
            self.in_flight_reads.fetch_sub(1, Ordering::AcqRel);
            return Err(ServiceError::Failed {
                service: selection.service_name(),
                detail: String::from("too many concurrent clipboard reads in flight"),
            });
        }
        self.dispatch_read(selection, format)
    }

    fn emit_read_error(
        &self,
        id: ClipboardRequestId,
        selection: ClipboardSelection,
        err: ServiceError,
    ) {
        self.emit(ClipboardEvent {
            id,
            selection,
            outcome: ClipboardOutcome::Read(Err(err)),
        });
    }

    fn dispatch_read(
        &self,
        selection: ClipboardSelection,
        format: ClipboardFormat,
    ) -> Result<mpsc::Receiver<Result<Option<ClipboardContent>, ServiceError>>, ServiceError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        if self.detached_reads {
            let reader = self.detached_reader;
            let guard = ReadGuard(Arc::clone(&self.in_flight_reads));
            thread::Builder::new()
                .name(String::from("clipboard-read"))
                .spawn(move || {
                    let _guard = guard;
                    let raw_format = match format {
                        ClipboardFormat::Png => ClipboardFormat::Image,
                        other => other,
                    };
                    let result = reader(selection, raw_format)
                        .and_then(|content| finish_worker_read(selection, format, content));
                    let _ = reply_tx.send(result);
                })
                .map_err(|_| ServiceError::Failed {
                    service: selection.service_name(),
                    detail: String::from("could not spawn clipboard reader thread"),
                })?;
        } else if let Err(err) = self.send_owner_command(
            OwnerCommand::Read {
                selection,
                format,
                reply: reply_tx,
            },
            selection.service_name(),
        ) {
            self.in_flight_reads.fetch_sub(1, Ordering::AcqRel);
            return Err(err);
        }
        Ok(reply_rx)
    }

    fn spawn_read_deadline(
        &self,
        id: ClipboardRequestId,
        selection: ClipboardSelection,
        reply_rx: mpsc::Receiver<Result<Option<ClipboardContent>, ServiceError>>,
    ) {
        let events_tx = self.events_tx.clone();
        let wake = Arc::clone(&self.wake);
        let timeout = self.read_timeout;
        let tracked_here = !self.detached_reads;
        let counter = Arc::clone(&self.in_flight_reads);

        if thread::Builder::new()
            .name(String::from("clipboard-deadline"))
            .spawn(move || {
                let _guard = tracked_here.then(|| ReadGuard(counter));
                let result = match reply_rx.recv_timeout(timeout) {
                    Ok(result) => result,
                    Err(mpsc::RecvTimeoutError::Timeout) => Err(ServiceError::TimedOut {
                        service: selection.service_name(),
                    }),
                    Err(mpsc::RecvTimeoutError::Disconnected) => Err(ServiceError::Failed {
                        service: selection.service_name(),
                        detail: String::from("clipboard reader terminated before replying"),
                    }),
                };
                let _ = events_tx.send(ClipboardEvent {
                    id,
                    selection,
                    outcome: ClipboardOutcome::Read(result),
                });
                wake();
            })
            .is_err()
        {
            if tracked_here {
                self.in_flight_reads.fetch_sub(1, Ordering::AcqRel);
            }
            self.emit_read_error(
                id,
                selection,
                ServiceError::Failed {
                    service: selection.service_name(),
                    detail: String::from("could not spawn clipboard deadline watcher"),
                },
            );
        }
    }

    /// Starts an asynchronous write of `content` to `selection`.
    ///
    /// Contents remain owned and served by the application's connection while this service lives.
    pub fn write(
        &self,
        selection: ClipboardSelection,
        content: ClipboardContent,
    ) -> ClipboardRequestId {
        let id = self.alloc_id();
        if let Err(err) =
            check_selection_supported(selection).and_then(|()| validate_content(&content))
        {
            self.emit(ClipboardEvent {
                id,
                selection,
                outcome: ClipboardOutcome::Write(Err(err)),
            });
            return id;
        }
        if let Err(err) = self.send_owner_command(
            OwnerCommand::Write {
                id,
                selection,
                content,
            },
            selection.service_name(),
        ) {
            self.emit(ClipboardEvent {
                id,
                selection,
                outcome: ClipboardOutcome::Write(Err(err)),
            });
        }
        id
    }

    /// Clears `selection` asynchronously.
    pub fn clear(&self, selection: ClipboardSelection) -> ClipboardRequestId {
        let id = self.alloc_id();
        if let Err(err) = check_selection_supported(selection) {
            self.emit(ClipboardEvent {
                id,
                selection,
                outcome: ClipboardOutcome::Write(Err(err)),
            });
            return id;
        }
        if let Err(err) = self.send_owner_command(
            OwnerCommand::Clear { id, selection },
            selection.service_name(),
        ) {
            self.emit(ClipboardEvent {
                id,
                selection,
                outcome: ClipboardOutcome::Write(Err(err)),
            });
        }
        id
    }

    /// Drains all completed clipboard events without blocking.
    pub fn drain_events(&self) -> Vec<ClipboardEvent> {
        let Ok(rx) = self.events_rx.lock() else {
            return Vec::new();
        };
        let mut events = Vec::new();
        while let Ok(event) = rx.try_recv() {
            events.push(event);
        }
        events
    }
}

impl Drop for ClipboardService {
    fn drop(&mut self) {
        let previous = self.owner.lock().map_or(OwnerState::Closed, |mut state| {
            std::mem::replace(&mut *state, OwnerState::Closed)
        });

        if let OwnerState::Running(running) = previous {
            let _ = running.commands.send(OwnerCommand::Shutdown);
            drop(running.commands);
            // Wait up to a bounded deadline so the OS clipboard is released cleanly in normal
            // shutdown, while a stalled write or read can never hang window close.
            if running.done.wait_timeout(self.drop_timeout) {
                let _ = running.handle.join();
            }
        }
    }
}

fn spawn_owner_thread<B: ClipboardBackend>(
    backend: B,
    owner_events: mpsc::Sender<ClipboardEvent>,
    owner_wake: WakeFn,
    done: Arc<OwnerDone>,
) -> Result<RunningOwner, String> {
    let (commands, cmd_rx) = mpsc::channel::<OwnerCommand>();
    let done_thread = Arc::clone(&done);
    let handle = thread::Builder::new()
        .name(String::from("clipboard-owner"))
        .spawn(move || {
            struct DoneGuard(Arc<OwnerDone>);
            impl Drop for DoneGuard {
                fn drop(&mut self) {
                    self.0.mark_finished();
                }
            }
            // Declare the guard before backend moves into the loop so backend drops first,
            // releasing the OS clipboard before `done` wakes `ClipboardService::drop`.
            let _done_guard = DoneGuard(done_thread);
            let mut backend = backend;
            while let Ok(command) = cmd_rx.recv() {
                match command {
                    OwnerCommand::Write {
                        id,
                        selection,
                        content,
                    } => {
                        let result = prepare_worker_write(selection, content)
                            .and_then(|prepared| backend.write(selection, prepared));
                        let _ = owner_events.send(ClipboardEvent {
                            id,
                            selection,
                            outcome: ClipboardOutcome::Write(result),
                        });
                        owner_wake();
                    }
                    OwnerCommand::Clear { id, selection } => {
                        let result = backend.clear(selection);
                        let _ = owner_events.send(ClipboardEvent {
                            id,
                            selection,
                            outcome: ClipboardOutcome::Write(result),
                        });
                        owner_wake();
                    }
                    OwnerCommand::Read {
                        selection,
                        format,
                        reply,
                    } => {
                        let raw_format = match format {
                            ClipboardFormat::Png => ClipboardFormat::Image,
                            other => other,
                        };
                        let result = backend
                            .read(selection, raw_format)
                            .and_then(|content| finish_worker_read(selection, format, content));
                        let _ = reply.send(result);
                    }
                    OwnerCommand::Shutdown => break,
                }
            }
            drop(backend);
        })
        .map_err(|err| format!("could not spawn clipboard owner thread: {err}"))?;

    Ok(RunningOwner {
        commands,
        handle,
        done,
    })
}

fn validate_content(content: &ClipboardContent) -> Result<(), ServiceError> {
    match content {
        ClipboardContent::Text(_) => Ok(()),
        ClipboardContent::Image(image) => image.validate(),
        ClipboardContent::Png(bytes) => validate_png_bytes(bytes, "clipboard"),
        ClipboardContent::Files(paths) => {
            if paths.is_empty() {
                Err(ServiceError::InvalidInput {
                    service: "clipboard",
                    reason: String::from("file list must not be empty"),
                })
            } else {
                Ok(())
            }
        }
    }
}

fn validate_png_bytes(bytes: &[u8], service: &'static str) -> Result<(), ServiceError> {
    if bytes.is_empty() {
        return Err(ServiceError::InvalidInput {
            service,
            reason: String::from("PNG image payload must not be empty"),
        });
    }
    if bytes.len() > MAX_CLIPBOARD_PNG_BYTES {
        return Err(ServiceError::InvalidInput {
            service,
            reason: format!(
                "PNG image payload ({} bytes) exceeds {} byte limit",
                bytes.len(),
                MAX_CLIPBOARD_PNG_BYTES
            ),
        });
    }
    Ok(())
}

fn prepare_worker_write(
    selection: ClipboardSelection,
    content: ClipboardContent,
) -> Result<ClipboardContent, ServiceError> {
    match content {
        ClipboardContent::Png(bytes) => {
            decode_png(&bytes, selection.service_name()).map(ClipboardContent::Image)
        }
        other => Ok(other),
    }
}

fn finish_worker_read(
    selection: ClipboardSelection,
    requested: ClipboardFormat,
    content: Option<ClipboardContent>,
) -> Result<Option<ClipboardContent>, ServiceError> {
    let service = selection.service_name();
    match (requested, content) {
        (ClipboardFormat::Png, Some(ClipboardContent::Image(image))) => {
            encode_png(&image, service).map(|bytes| Some(ClipboardContent::Png(bytes)))
        }
        (ClipboardFormat::Image, Some(ClipboardContent::Image(image))) => {
            image.validate()?;
            Ok(Some(ClipboardContent::Image(image)))
        }
        (_, other) => Ok(other),
    }
}

fn encode_png(image: &ClipboardImage, service: &'static str) -> Result<Vec<u8>, ServiceError> {
    image.validate()?;
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, image.width, image.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().map_err(|err| ServiceError::Failed {
            service,
            detail: format!("PNG header encode failed: {err}"),
        })?;
        writer
            .write_image_data(&image.rgba)
            .map_err(|err| ServiceError::Failed {
                service,
                detail: format!("PNG encode failed: {err}"),
            })?;
    }
    if out.len() > MAX_CLIPBOARD_PNG_BYTES {
        return Err(ServiceError::Failed {
            service,
            detail: format!(
                "encoded PNG ({} bytes) exceeds {} byte limit",
                out.len(),
                MAX_CLIPBOARD_PNG_BYTES
            ),
        });
    }
    Ok(out)
}

fn decode_png(bytes: &[u8], service: &'static str) -> Result<ClipboardImage, ServiceError> {
    validate_png_bytes(bytes, service)?;
    let limits = png::Limits {
        bytes: MAX_CLIPBOARD_IMAGE_RGBA_BYTES,
    };
    let mut decoder = png::Decoder::new_with_limits(Cursor::new(bytes), limits);
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
    let mut reader = decoder
        .read_info()
        .map_err(|err| ServiceError::InvalidInput {
            service,
            reason: format!("invalid PNG clipboard image: {err}"),
        })?;
    let info = reader.info();
    if info.width == 0 || info.height == 0 {
        return Err(ServiceError::InvalidInput {
            service,
            reason: String::from("PNG image dimensions must be non-zero"),
        });
    }
    if info.width > MAX_CLIPBOARD_IMAGE_DIM || info.height > MAX_CLIPBOARD_IMAGE_DIM {
        return Err(ServiceError::InvalidInput {
            service,
            reason: format!(
                "PNG image dimensions {}x{} exceed maximum {}x{}",
                info.width, info.height, MAX_CLIPBOARD_IMAGE_DIM, MAX_CLIPBOARD_IMAGE_DIM
            ),
        });
    }
    let size = reader
        .output_buffer_size()
        .ok_or_else(|| ServiceError::InvalidInput {
            service,
            reason: String::from("PNG image buffer size overflow"),
        })?;
    if size > MAX_CLIPBOARD_IMAGE_RGBA_BYTES {
        return Err(ServiceError::InvalidInput {
            service,
            reason: format!(
                "decoded PNG buffer ({size} bytes) exceeds {MAX_CLIPBOARD_IMAGE_RGBA_BYTES} byte limit"
            ),
        });
    }
    let mut buf = vec![0u8; size];
    let frame = reader
        .next_frame(&mut buf)
        .map_err(|err| ServiceError::InvalidInput {
            service,
            reason: format!("invalid PNG clipboard frame: {err}"),
        })?;
    let rgba = match frame.color_type {
        png::ColorType::Rgba => buf[..frame.buffer_size()].to_vec(),
        png::ColorType::Rgb => {
            let src = &buf[..frame.buffer_size()];
            let rgba_len = (src.len() / 3).saturating_mul(4);
            if rgba_len > MAX_CLIPBOARD_IMAGE_RGBA_BYTES {
                return Err(ServiceError::InvalidInput {
                    service,
                    reason: format!(
                        "decoded RGBA image ({rgba_len} bytes) exceeds {MAX_CLIPBOARD_IMAGE_RGBA_BYTES} byte limit"
                    ),
                });
            }
            let mut dst = Vec::with_capacity(rgba_len);
            for chunk in src.chunks_exact(3) {
                dst.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            dst
        }
        other => {
            return Err(ServiceError::InvalidInput {
                service,
                reason: format!("unsupported PNG color type for clipboard: {other:?}"),
            });
        }
    };
    let image = ClipboardImage {
        width: frame.width,
        height: frame.height,
        rgba,
    };
    image.validate()?;
    Ok(image)
}

fn check_selection_supported(selection: ClipboardSelection) -> Result<(), ServiceError> {
    if selection == ClipboardSelection::Primary && !cfg!(all(unix, not(target_os = "macos"))) {
        Err(ServiceError::Unsupported {
            service: selection.service_name(),
        })
    } else {
        Ok(())
    }
}

#[derive(Default)]
struct ArboardBackend {
    clipboard: Option<arboard::Clipboard>,
}

impl ArboardBackend {
    fn clipboard(
        &mut self,
        selection: ClipboardSelection,
    ) -> Result<&mut arboard::Clipboard, ServiceError> {
        if self.clipboard.is_none() {
            let instance = arboard::Clipboard::new()
                .map_err(|err| map_arboard_error(err, selection.service_name()))?;
            self.clipboard = Some(instance);
        }
        self.clipboard.as_mut().ok_or_else(|| ServiceError::Failed {
            service: selection.service_name(),
            detail: String::from("clipboard was not initialized"),
        })
    }
}

impl ClipboardBackend for ArboardBackend {
    fn read(
        &mut self,
        selection: ClipboardSelection,
        format: ClipboardFormat,
    ) -> Result<Option<ClipboardContent>, ServiceError> {
        let clipboard = self.clipboard(selection)?;
        read_with_arboard(clipboard, selection, format)
    }

    fn write(
        &mut self,
        selection: ClipboardSelection,
        content: ClipboardContent,
    ) -> Result<(), ServiceError> {
        let clipboard = self.clipboard(selection)?;
        write_with_arboard(clipboard, selection, content)
    }

    fn clear(&mut self, selection: ClipboardSelection) -> Result<(), ServiceError> {
        let clipboard = self.clipboard(selection)?;
        clear_with_arboard(clipboard, selection)
    }

    fn supports_detached_reads(&self) -> bool {
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            std::env::var_os("WAYLAND_DISPLAY").is_some()
        }
        #[cfg(not(all(unix, not(target_os = "macos"))))]
        {
            false
        }
    }

    fn read_detached(
        selection: ClipboardSelection,
        format: ClipboardFormat,
    ) -> Result<Option<ClipboardContent>, ServiceError> {
        let mut clipboard = arboard::Clipboard::new()
            .map_err(|err| map_arboard_error(err, selection.service_name()))?;
        read_with_arboard(&mut clipboard, selection, format)
    }
}

fn read_with_arboard(
    clipboard: &mut arboard::Clipboard,
    selection: ClipboardSelection,
    format: ClipboardFormat,
) -> Result<Option<ClipboardContent>, ServiceError> {
    check_selection_supported(selection)?;
    let service = selection.service_name();
    let get = configure_get(clipboard.get(), selection);
    let result = match format {
        ClipboardFormat::Text => get.text().map(ClipboardContent::Text),
        ClipboardFormat::Image | ClipboardFormat::Png => get.image().and_then(|img| {
            let width = u32::try_from(img.width).map_err(|_| arboard::Error::ConversionFailure)?;
            let height =
                u32::try_from(img.height).map_err(|_| arboard::Error::ConversionFailure)?;
            Ok(ClipboardContent::Image(ClipboardImage {
                width,
                height,
                rgba: img.bytes.into_owned(),
            }))
        }),
        ClipboardFormat::Files => get.file_list().map(ClipboardContent::Files),
    };
    match result {
        Ok(content) => Ok(Some(content)),
        Err(arboard::Error::ContentNotAvailable) => Ok(None),
        Err(err) => Err(map_arboard_error(err, service)),
    }
}

fn write_with_arboard(
    clipboard: &mut arboard::Clipboard,
    selection: ClipboardSelection,
    content: ClipboardContent,
) -> Result<(), ServiceError> {
    check_selection_supported(selection)?;
    let service = selection.service_name();
    let set = configure_set(clipboard.set(), selection);
    let result = match content {
        ClipboardContent::Text(text) => set.text(text),
        ClipboardContent::Image(image) => {
            let Ok(width) = usize::try_from(image.width) else {
                return Err(ServiceError::InvalidInput {
                    service,
                    reason: String::from("image width exceeds addressable size"),
                });
            };
            let Ok(height) = usize::try_from(image.height) else {
                return Err(ServiceError::InvalidInput {
                    service,
                    reason: String::from("image height exceeds addressable size"),
                });
            };
            set.image(arboard::ImageData {
                width,
                height,
                bytes: Cow::Owned(image.rgba),
            })
        }
        ClipboardContent::Png(bytes) => {
            let image = decode_png(&bytes, service)?;
            let Ok(width) = usize::try_from(image.width) else {
                return Err(ServiceError::InvalidInput {
                    service,
                    reason: String::from("image width exceeds addressable size"),
                });
            };
            let Ok(height) = usize::try_from(image.height) else {
                return Err(ServiceError::InvalidInput {
                    service,
                    reason: String::from("image height exceeds addressable size"),
                });
            };
            set.image(arboard::ImageData {
                width,
                height,
                bytes: Cow::Owned(image.rgba),
            })
        }
        ClipboardContent::Files(paths) => set.file_list(&paths),
    };
    result.map_err(|err| map_arboard_error(err, service))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn clear_with_arboard(
    clipboard: &mut arboard::Clipboard,
    selection: ClipboardSelection,
) -> Result<(), ServiceError> {
    use arboard::ClearExtLinux as _;
    let service = selection.service_name();
    clipboard
        .clear_with()
        .clipboard(linux_kind(selection))
        .map_err(|err| map_arboard_error(err, service))
}

#[cfg(not(all(unix, not(target_os = "macos"))))]
fn clear_with_arboard(
    clipboard: &mut arboard::Clipboard,
    selection: ClipboardSelection,
) -> Result<(), ServiceError> {
    check_selection_supported(selection)?;
    let service = selection.service_name();
    clipboard
        .clear_with()
        .default()
        .map_err(|err| map_arboard_error(err, service))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn linux_kind(selection: ClipboardSelection) -> arboard::LinuxClipboardKind {
    match selection {
        ClipboardSelection::Clipboard => arboard::LinuxClipboardKind::Clipboard,
        ClipboardSelection::Primary => arboard::LinuxClipboardKind::Primary,
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn configure_get(get: arboard::Get<'_>, selection: ClipboardSelection) -> arboard::Get<'_> {
    use arboard::GetExtLinux as _;
    get.clipboard(linux_kind(selection))
}

#[cfg(not(all(unix, not(target_os = "macos"))))]
fn configure_get(get: arboard::Get<'_>, _selection: ClipboardSelection) -> arboard::Get<'_> {
    get
}

#[cfg(all(unix, not(target_os = "macos")))]
fn configure_set(set: arboard::Set<'_>, selection: ClipboardSelection) -> arboard::Set<'_> {
    use arboard::SetExtLinux as _;
    set.clipboard(linux_kind(selection))
}

#[cfg(not(all(unix, not(target_os = "macos"))))]
fn configure_set(set: arboard::Set<'_>, _selection: ClipboardSelection) -> arboard::Set<'_> {
    set
}

fn map_arboard_error(err: arboard::Error, service: &'static str) -> ServiceError {
    match err {
        arboard::Error::ClipboardNotSupported => ServiceError::Unsupported { service },
        other => ServiceError::Failed {
            service,
            detail: other.to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Condvar, Mutex};

    struct FakeWake {
        count: Mutex<usize>,
        cv: Condvar,
    }

    impl FakeWake {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                count: Mutex::new(0),
                cv: Condvar::new(),
            })
        }

        fn callback(self: &Arc<Self>) -> WakeFn {
            let this = Arc::clone(self);
            Arc::new(move || {
                let mut count = this.count.lock().expect("lock");
                *count += 1;
                this.cv.notify_all();
            })
        }

        fn wait_for_event(&self, service: &ClipboardService) -> ClipboardEvent {
            let mut seen = *self.count.lock().expect("lock");
            loop {
                if let Some(event) = service.drain_events().into_iter().next() {
                    return event;
                }
                let guard = self.count.lock().expect("lock");
                let guard = self
                    .cv
                    .wait_while(guard, |count| *count == seen)
                    .expect("condvar");
                seen = *guard;
            }
        }
    }

    type Gate = Arc<(Mutex<bool>, Condvar)>;

    struct FakeBackend {
        clipboard: Option<ClipboardContent>,
        primary: Option<ClipboardContent>,
        block_reads_until: Option<Gate>,
        block_writes_until: Option<(Gate, Gate)>,
    }

    impl FakeBackend {
        fn new() -> Self {
            Self {
                clipboard: None,
                primary: None,
                block_reads_until: None,
                block_writes_until: None,
            }
        }
    }

    impl ClipboardBackend for FakeBackend {
        fn read(
            &mut self,
            selection: ClipboardSelection,
            format: ClipboardFormat,
        ) -> Result<Option<ClipboardContent>, ServiceError> {
            if let Some(gate) = &self.block_reads_until {
                let guard = gate.0.lock().expect("lock");
                let _guard = gate.1.wait_while(guard, |open| !*open).expect("condvar");
            }
            let slot = match selection {
                ClipboardSelection::Clipboard => &self.clipboard,
                ClipboardSelection::Primary => &self.primary,
            };
            let matches = match (slot, format) {
                (Some(ClipboardContent::Text(_)), ClipboardFormat::Text)
                | (Some(ClipboardContent::Image(_)), ClipboardFormat::Image)
                | (Some(ClipboardContent::Files(_)), ClipboardFormat::Files) => slot.clone(),
                _ => None,
            };
            Ok(matches)
        }

        fn write(
            &mut self,
            selection: ClipboardSelection,
            content: ClipboardContent,
        ) -> Result<(), ServiceError> {
            if let Some((entered, gate)) = &self.block_writes_until {
                *entered.0.lock().expect("lock") = true;
                entered.1.notify_all();
                let guard = gate.0.lock().expect("lock");
                let _guard = gate.1.wait_while(guard, |open| !*open).expect("condvar");
            }
            match selection {
                ClipboardSelection::Clipboard => self.clipboard = Some(content),
                ClipboardSelection::Primary => self.primary = Some(content),
            }
            Ok(())
        }

        fn clear(&mut self, selection: ClipboardSelection) -> Result<(), ServiceError> {
            match selection {
                ClipboardSelection::Clipboard => self.clipboard = None,
                ClipboardSelection::Primary => self.primary = None,
            }
            Ok(())
        }
    }

    #[test]
    fn worker_stays_idle_until_first_valid_operation() {
        let wake = FakeWake::new();
        let service = ClipboardService::from_backend(
            FakeBackend::new(),
            wake.callback(),
            Duration::from_secs(1),
            DEFAULT_DROP_TIMEOUT,
        );
        assert!(matches!(
            *service.owner.lock().expect("lock"),
            OwnerState::Idle(_)
        ));
        // Invalid write must not start the owner thread.
        service.write(
            ClipboardSelection::Clipboard,
            ClipboardContent::Files(Vec::new()),
        );
        let _ = wake.wait_for_event(&service);
        assert!(matches!(
            *service.owner.lock().expect("lock"),
            OwnerState::Idle(_)
        ));
    }

    #[test]
    fn round_trips_text_image_files_and_primary_via_waker() {
        let wake = FakeWake::new();
        let service = ClipboardService::from_backend(
            FakeBackend::new(),
            wake.callback(),
            Duration::from_secs(1),
            DEFAULT_DROP_TIMEOUT,
        );

        let write_id = service.write(
            ClipboardSelection::Clipboard,
            ClipboardContent::Text(String::from("hello")),
        );
        let event = wake.wait_for_event(&service);
        assert_eq!(event.id, write_id);
        assert_eq!(event.outcome, ClipboardOutcome::Write(Ok(())));

        let read_id = service.read(ClipboardSelection::Clipboard, ClipboardFormat::Text);
        let event = wake.wait_for_event(&service);
        assert_eq!(event.id, read_id);
        assert_eq!(
            event.outcome,
            ClipboardOutcome::Read(Ok(Some(ClipboardContent::Text(String::from("hello")))))
        );

        let image = ClipboardImage {
            width: 2,
            height: 1,
            rgba: vec![255, 0, 0, 255, 0, 255, 0, 255],
        };
        let write_img = service.write(
            ClipboardSelection::Clipboard,
            ClipboardContent::Image(image.clone()),
        );
        assert_eq!(
            wake.wait_for_event(&service).outcome,
            ClipboardOutcome::Write(Ok(()))
        );
        let _ = write_img;

        service.read(ClipboardSelection::Clipboard, ClipboardFormat::Image);
        assert_eq!(
            wake.wait_for_event(&service).outcome,
            ClipboardOutcome::Read(Ok(Some(ClipboardContent::Image(image))))
        );

        let files = vec![PathBuf::from("/tmp/a.txt"), PathBuf::from("/tmp/b.txt")];
        service.write(
            ClipboardSelection::Clipboard,
            ClipboardContent::Files(files.clone()),
        );
        assert_eq!(
            wake.wait_for_event(&service).outcome,
            ClipboardOutcome::Write(Ok(()))
        );
        service.read(ClipboardSelection::Clipboard, ClipboardFormat::Files);
        assert_eq!(
            wake.wait_for_event(&service).outcome,
            ClipboardOutcome::Read(Ok(Some(ClipboardContent::Files(files))))
        );

        service.clear(ClipboardSelection::Clipboard);
        assert_eq!(
            wake.wait_for_event(&service).outcome,
            ClipboardOutcome::Write(Ok(()))
        );
        service.read(ClipboardSelection::Clipboard, ClipboardFormat::Text);
        assert_eq!(
            wake.wait_for_event(&service).outcome,
            ClipboardOutcome::Read(Ok(None))
        );
    }

    #[test]
    fn hung_peer_times_out_without_blocking_caller() {
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let wake = FakeWake::new();
        let mut backend = FakeBackend::new();
        backend.block_reads_until = Some(Arc::clone(&gate));
        let service = ClipboardService::from_backend(
            backend,
            wake.callback(),
            Duration::from_millis(20),
            Duration::from_millis(20),
        );

        let id = service.read(ClipboardSelection::Clipboard, ClipboardFormat::Text);
        let event = wake.wait_for_event(&service);
        assert_eq!(event.id, id);
        assert_eq!(
            event.outcome,
            ClipboardOutcome::Read(Err(ServiceError::TimedOut {
                service: "clipboard",
            }))
        );

        // Unblock the fake backend so its worker exits cleanly on drop.
        *gate.0.lock().expect("lock") = true;
        gate.1.notify_all();
    }

    #[test]
    fn drop_does_not_hang_when_owner_is_blocked_in_write() {
        let entered = Arc::new((Mutex::new(false), Condvar::new()));
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let wake = FakeWake::new();
        let mut backend = FakeBackend::new();
        backend.block_writes_until = Some((Arc::clone(&entered), Arc::clone(&gate)));
        let service = ClipboardService::from_backend(
            backend,
            wake.callback(),
            Duration::from_secs(1),
            Duration::from_millis(20),
        );

        service.write(
            ClipboardSelection::Clipboard,
            ClipboardContent::Text(String::from("stalled")),
        );
        let guard = entered.0.lock().expect("lock");
        let _guard = entered.1.wait_while(guard, |seen| !*seen).expect("condvar");

        // Drop must return after the bounded drop_timeout even while the write is still blocked.
        let started = Instant::now();
        drop(service);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "ClipboardService::drop hung on a blocked write"
        );

        // Release the blocked background thread so the test process exits cleanly.
        *gate.0.lock().expect("lock") = true;
        gate.1.notify_all();
    }

    #[test]
    fn rejects_invalid_images_and_empty_file_lists() {
        let wake = FakeWake::new();
        let service = ClipboardService::from_backend(
            FakeBackend::new(),
            wake.callback(),
            Duration::from_secs(1),
            DEFAULT_DROP_TIMEOUT,
        );

        service.write(
            ClipboardSelection::Clipboard,
            ClipboardContent::Image(ClipboardImage {
                width: 2,
                height: 2,
                rgba: vec![0; 4],
            }),
        );
        assert!(matches!(
            wake.wait_for_event(&service).outcome,
            ClipboardOutcome::Write(Err(ServiceError::InvalidInput { .. }))
        ));

        service.write(
            ClipboardSelection::Clipboard,
            ClipboardContent::Files(Vec::new()),
        );
        assert!(matches!(
            wake.wait_for_event(&service).outcome,
            ClipboardOutcome::Write(Err(ServiceError::InvalidInput { .. }))
        ));
    }

    #[test]
    fn detached_reads_keep_in_flight_counter_balanced() {
        struct DetachedFake;
        impl ClipboardBackend for DetachedFake {
            fn read(
                &mut self,
                _: ClipboardSelection,
                _: ClipboardFormat,
            ) -> Result<Option<ClipboardContent>, ServiceError> {
                Ok(None)
            }
            fn write(
                &mut self,
                _: ClipboardSelection,
                _: ClipboardContent,
            ) -> Result<(), ServiceError> {
                Ok(())
            }
            fn clear(&mut self, _: ClipboardSelection) -> Result<(), ServiceError> {
                Ok(())
            }
            fn supports_detached_reads(&self) -> bool {
                true
            }
            fn read_detached(
                _: ClipboardSelection,
                _: ClipboardFormat,
            ) -> Result<Option<ClipboardContent>, ServiceError> {
                Ok(Some(ClipboardContent::Text(String::from("ok"))))
            }
        }

        let wake = FakeWake::new();
        let service = ClipboardService::from_backend(
            DetachedFake,
            wake.callback(),
            Duration::from_secs(1),
            DEFAULT_DROP_TIMEOUT,
        );
        for _ in 0..3 {
            service.read(ClipboardSelection::Clipboard, ClipboardFormat::Text);
            assert_eq!(
                wake.wait_for_event(&service).outcome,
                ClipboardOutcome::Read(Ok(Some(ClipboardContent::Text(String::from("ok")))))
            );
        }
    }

    #[test]
    #[ignore = "requires an isolated compositor; set TUI_LIPAN_ISOLATED_CLIPBOARD_TEST=1"]
    fn live_isolated_wayland_round_trip() {
        assert_eq!(
            std::env::var("TUI_LIPAN_ISOLATED_CLIPBOARD_TEST").as_deref(),
            Ok("1"),
            "refusing to touch a live desktop clipboard"
        );
        assert!(
            std::env::var_os("WAYLAND_DISPLAY").is_some(),
            "isolated Wayland compositor (WAYLAND_DISPLAY) is missing"
        );
        let wake = FakeWake::new();
        let service = ClipboardService::from_backend(
            ArboardBackend::default(),
            wake.callback(),
            Duration::from_secs(2),
            DEFAULT_DROP_TIMEOUT,
        );

        service.write(
            ClipboardSelection::Clipboard,
            ClipboardContent::Text(String::from("clipboard-ok")),
        );
        assert_eq!(
            wake.wait_for_event(&service).outcome,
            ClipboardOutcome::Write(Ok(()))
        );
        service.read(ClipboardSelection::Clipboard, ClipboardFormat::Text);
        assert_eq!(
            wake.wait_for_event(&service).outcome,
            ClipboardOutcome::Read(Ok(Some(ClipboardContent::Text(String::from(
                "clipboard-ok"
            )))))
        );

        service.write(
            ClipboardSelection::Primary,
            ClipboardContent::Text(String::from("primary-ok")),
        );
        assert_eq!(
            wake.wait_for_event(&service).outcome,
            ClipboardOutcome::Write(Ok(()))
        );
        service.read(ClipboardSelection::Primary, ClipboardFormat::Text);
        assert_eq!(
            wake.wait_for_event(&service).outcome,
            ClipboardOutcome::Read(Ok(Some(ClipboardContent::Text(String::from("primary-ok")))))
        );

        let image = ClipboardImage {
            width: 2,
            height: 2,
            rgba: vec![
                255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
            ],
        };
        service.write(
            ClipboardSelection::Clipboard,
            ClipboardContent::Image(image.clone()),
        );
        assert_eq!(
            wake.wait_for_event(&service).outcome,
            ClipboardOutcome::Write(Ok(()))
        );
        service.read(ClipboardSelection::Clipboard, ClipboardFormat::Image);
        assert_eq!(
            wake.wait_for_event(&service).outcome,
            ClipboardOutcome::Read(Ok(Some(ClipboardContent::Image(image))))
        );

        let sample = std::env::current_dir()
            .expect("cwd")
            .join("Cargo.toml")
            .canonicalize()
            .expect("canonical Cargo.toml");
        service.write(
            ClipboardSelection::Clipboard,
            ClipboardContent::Files(vec![sample.clone()]),
        );
        assert_eq!(
            wake.wait_for_event(&service).outcome,
            ClipboardOutcome::Write(Ok(()))
        );
        service.read(ClipboardSelection::Clipboard, ClipboardFormat::Files);
        assert_eq!(
            wake.wait_for_event(&service).outcome,
            ClipboardOutcome::Read(Ok(Some(ClipboardContent::Files(vec![sample]))))
        );

        service.clear(ClipboardSelection::Clipboard);
        assert_eq!(
            wake.wait_for_event(&service).outcome,
            ClipboardOutcome::Write(Ok(()))
        );
    }

    #[test]
    fn png_encode_decode_runs_on_worker_and_enforces_size_limits() {
        let wake = FakeWake::new();
        let backend = FakeBackend::new();
        let service = ClipboardService::from_backend(
            backend,
            wake.callback(),
            Duration::from_secs(1),
            Duration::from_millis(200),
        );

        let original = ClipboardImage {
            width: 2,
            height: 2,
            rgba: vec![
                255, 0, 0, 255, 0, 255, 0, 128, // row 0
                0, 0, 255, 255, 255, 255, 255, 0, // row 1
            ],
        };
        let encoded = encode_png(&original, "clipboard").expect("encode");

        // Write PNG -> worker decodes to RGBA8 -> read back as Image & Png.
        service.write(
            ClipboardSelection::Clipboard,
            ClipboardContent::Png(encoded),
        );
        assert_eq!(
            wake.wait_for_event(&service).outcome,
            ClipboardOutcome::Write(Ok(()))
        );

        service.read(ClipboardSelection::Clipboard, ClipboardFormat::Image);
        assert_eq!(
            wake.wait_for_event(&service).outcome,
            ClipboardOutcome::Read(Ok(Some(ClipboardContent::Image(original.clone()))))
        );

        service.read(ClipboardSelection::Clipboard, ClipboardFormat::Png);
        let read_png = match wake.wait_for_event(&service).outcome {
            ClipboardOutcome::Read(Ok(Some(ClipboardContent::Png(bytes)))) => bytes,
            other => panic!("expected PNG read, got {other:?}"),
        };
        assert_eq!(
            decode_png(&read_png, "clipboard").expect("decode"),
            original
        );

        // Corrupt PNG is rejected asynchronously by the worker.
        service.write(
            ClipboardSelection::Clipboard,
            ClipboardContent::Png(b"not a png".to_vec()),
        );
        assert!(matches!(
            wake.wait_for_event(&service).outcome,
            ClipboardOutcome::Write(Err(ServiceError::InvalidInput { .. }))
        ));

        // Oversized PNG payload is rejected before decoding.
        service.write(
            ClipboardSelection::Clipboard,
            ClipboardContent::Png(vec![0u8; MAX_CLIPBOARD_PNG_BYTES + 1]),
        );
        assert!(matches!(
            wake.wait_for_event(&service).outcome,
            ClipboardOutcome::Write(Err(ServiceError::InvalidInput { .. }))
        ));

        // Oversized image dimensions are rejected.
        let oversized = ClipboardImage {
            width: MAX_CLIPBOARD_IMAGE_DIM + 1,
            height: 1,
            rgba: Vec::new(),
        };
        assert!(matches!(
            oversized.validate(),
            Err(ServiceError::InvalidInput { .. })
        ));
    }
}
