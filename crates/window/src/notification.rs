use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};

use tui_lipan::host::ActivationToken;

use crate::host::Waker;
use crate::services::ServiceError;

/// Notification priority / urgency level.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum NotificationUrgency {
    Low,
    #[default]
    Normal,
    Critical,
}

/// Auto-expiration timeout for a desktop notification.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum NotificationTimeout {
    /// Let the notification server choose its default timeout.
    #[default]
    Default,
    /// Do not auto-expire the notification.
    Never,
    /// Expire after the given duration in milliseconds (clamped to at least 1 ms).
    Millis(u32),
}

/// Platform identifier for a posted notification, usable to replace or close it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NotificationId(pub u32);

/// Monotonic identifier correlating an async notification call with its completion event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NotificationRequestId(pub u64);

/// Desktop notification request. Untrusted text is sanitized and markup-escaped before delivery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notification {
    pub summary: String,
    pub body: String,
    pub urgency: NotificationUrgency,
    pub timeout: NotificationTimeout,
    /// Replace an existing notification instead of creating a new one.
    pub replaces: Option<NotificationId>,
}

/// Completion result for an asynchronous notification operation, or what became of the
/// notification a [`send`](NotificationService::send) posted.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum NotificationOutcome {
    Sent(Result<NotificationId, ServiceError>),
    Closed(Result<(), ServiceError>),
    /// The user clicked the notification. A token, where the platform gives one, lets a window
    /// take focus.
    Clicked(Option<ActivationToken>),
    /// The notification went away without a click, or too many came after it to keep following
    /// it.
    Dismissed,
}

/// Completed notification operation delivered to the application.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationEvent {
    pub id: NotificationRequestId,
    pub outcome: NotificationOutcome,
}

/// Sanitizes plain-text notification fields (summary, app name) by collapsing line breaks and
/// stripping control characters.
pub fn sanitize_plain_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\n' | '\r' | '\t' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Sanitizes plain-text notification body text by stripping control characters other than `\n`
/// and `\t` without escaping XML/Pango markup entities.
pub fn sanitize_plain_body(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\n' | '\t' => out.push(ch),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Escapes XML/Pango markup entities in untrusted notification body text and strips control
/// characters other than `\n` and `\t`.
pub fn escape_markup(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\n' | '\t' => out.push(ch),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
fn format_freedesktop_body(text: &str, supports_body_markup: bool) -> String {
    if supports_body_markup {
        escape_markup(text)
    } else {
        sanitize_plain_body(text)
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn build_windows_toast_xml(notification: &Notification) -> String {
    let summary = escape_markup(&sanitize_plain_text(&notification.summary));
    let body = escape_markup(&notification.body);
    let duration = match notification.timeout {
        NotificationTimeout::Default => "",
        NotificationTimeout::Never => " duration=\"long\"",
        NotificationTimeout::Millis(ms) if ms > 7_000 => " duration=\"long\"",
        NotificationTimeout::Millis(_) => " duration=\"short\"",
    };
    let scenario = match notification.urgency {
        NotificationUrgency::Critical => " scenario=\"reminder\"",
        NotificationUrgency::Low | NotificationUrgency::Normal => "",
    };
    let audio = match notification.urgency {
        NotificationUrgency::Low => "<audio silent=\"true\"/>",
        NotificationUrgency::Normal | NotificationUrgency::Critical => "",
    };
    if body.is_empty() {
        format!(
            "<toast{duration}{scenario}><visual><binding template=\"ToastGeneric\"><text>{summary}</text></binding></visual>{audio}</toast>"
        )
    } else {
        format!(
            "<toast{duration}{scenario}><visual><binding template=\"ToastGeneric\"><text>{summary}</text><text>{body}</text></binding></visual>{audio}</toast>"
        )
    }
}

/// The AUMID Windows shows the app's toasts under: its app id, or else its executable's name.
/// Whitespace and backslashes, which an AUMID and its registry key cannot hold, become dashes.
#[cfg_attr(not(windows), allow(dead_code))]
fn windows_app_id(app_id: Option<&str>, executable: Option<&str>) -> String {
    const LONGEST: usize = 128;
    [app_id, executable, Some("tui-lipan-desktop")]
        .into_iter()
        .flatten()
        .map(|name| {
            name.trim()
                .chars()
                .filter(|c| !c.is_control())
                .map(|c| {
                    if c.is_whitespace() || c == '\\' {
                        '-'
                    } else {
                        c
                    }
                })
                .take(LONGEST)
                .collect::<String>()
        })
        .find(|id| !id.is_empty())
        .unwrap_or_default()
}

type WakeFn = Arc<dyn Fn() + Send + Sync>;

/// What a platform tells of a notification it shows.
#[derive(Debug)]
enum Signal {
    Clicked(NotificationId, Option<ActivationToken>),
    /// macOS does not tell when a notification goes away.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    Closed(NotificationId),
}

/// Where a backend reports [`Signal`]s, from any thread.
type Signals = Arc<dyn Fn(Signal) + Send + Sync>;

trait NotificationBackend: Send + 'static {
    /// Report clicks and closes of the notifications sent from now on through `signals`.
    fn listen(&mut self, signals: Signals);
    fn send(&mut self, notification: Notification) -> Result<NotificationId, ServiceError>;
    fn close(&mut self, id: NotificationId) -> Result<(), ServiceError>;
}

/// How many posted notifications are followed for clicks. The oldest is dismissed past it, so a
/// server that never reports closes does not make the list grow.
const FOLLOWED: usize = 64;

/// The notifications posted and not yet clicked or closed, oldest first.
#[derive(Default)]
struct Posted(VecDeque<(NotificationId, NotificationRequestId)>);

impl Posted {
    fn take(&mut self, id: NotificationId) -> Option<NotificationRequestId> {
        let index = self.0.iter().position(|(posted, _)| *posted == id)?;
        self.0.remove(index).map(|(_, request)| request)
    }

    /// Follow `id`, posted by `request`, and return the requests no longer followed: the one it
    /// replaced, and the oldest past [`FOLLOWED`].
    fn post(
        &mut self,
        id: NotificationId,
        request: NotificationRequestId,
    ) -> Vec<NotificationRequestId> {
        let mut dropped: Vec<_> = self.take(id).into_iter().collect();
        self.0.push_back((id, request));
        while self.0.len() > FOLLOWED {
            dropped.extend(self.0.pop_front().map(|(_, request)| request));
        }
        dropped
    }
}

enum Command {
    Send {
        request: NotificationRequestId,
        notification: Notification,
    },
    Close {
        request: NotificationRequestId,
        id: NotificationId,
    },
    Signal(Signal),
    Shutdown,
}

type BackendSpawner = Box<
    dyn FnOnce(mpsc::Sender<NotificationEvent>, WakeFn) -> Result<RunningWorker, String> + Send,
>;

struct RunningWorker {
    commands: mpsc::Sender<Command>,
    handle: JoinHandle<()>,
}

enum WorkerState {
    Idle(Option<BackendSpawner>),
    Running(RunningWorker),
    Closed,
}

/// Non-blocking desktop notification service with a lazily spawned worker thread.
///
/// No worker thread is created until the first valid notification call. Operations run off-thread
/// and wake the event loop through `Waker` when complete.
pub struct NotificationService {
    next_request: AtomicU64,
    worker: Mutex<WorkerState>,
    events_tx: mpsc::Sender<NotificationEvent>,
    events_rx: Mutex<mpsc::Receiver<NotificationEvent>>,
    wake: WakeFn,
}

impl NotificationService {
    /// Creates a notification service for the app people know as `app_name`, which the system
    /// knows as `app_id` where it keys notifications on an id (Windows).
    pub fn new(app_name: impl Into<String>, app_id: Option<&str>, waker: Waker) -> Self {
        let app_name = sanitize_plain_text(&app_name.into());
        Self::from_backend(
            PlatformBackend::new(app_name, app_id),
            Arc::new(move || {
                waker.wake();
            }),
        )
    }

    fn from_backend<B: NotificationBackend>(backend: B, wake: WakeFn) -> Self {
        let (events_tx, events_rx) = mpsc::channel();
        let spawner: BackendSpawner =
            Box::new(move |worker_tx, worker_wake| spawn_worker(backend, worker_tx, worker_wake));
        Self {
            next_request: AtomicU64::new(1),
            worker: Mutex::new(WorkerState::Idle(Some(spawner))),
            events_tx,
            events_rx: Mutex::new(events_rx),
            wake,
        }
    }

    fn send_command(&self, command: Command) -> Result<(), ServiceError> {
        let mut state = self.worker.lock().map_err(|_| ServiceError::Failed {
            service: "notifications",
            detail: String::from("notification worker state lock poisoned"),
        })?;

        if let WorkerState::Idle(spawner) = &mut *state {
            let Some(spawn) = spawner.take() else {
                *state = WorkerState::Closed;
                return Err(ServiceError::Failed {
                    service: "notifications",
                    detail: String::from("notification worker failed to initialize"),
                });
            };
            match spawn(self.events_tx.clone(), Arc::clone(&self.wake)) {
                Ok(running) => *state = WorkerState::Running(running),
                Err(detail) => {
                    *state = WorkerState::Closed;
                    return Err(ServiceError::Failed {
                        service: "notifications",
                        detail,
                    });
                }
            }
        }

        match &*state {
            WorkerState::Running(running) => {
                running
                    .commands
                    .send(command)
                    .map_err(|_| ServiceError::Failed {
                        service: "notifications",
                        detail: String::from("notification worker is closed"),
                    })
            }
            WorkerState::Idle(_) | WorkerState::Closed => Err(ServiceError::Failed {
                service: "notifications",
                detail: String::from("notification worker is closed"),
            }),
        }
    }

    fn alloc_request(&self) -> NotificationRequestId {
        NotificationRequestId(self.next_request.fetch_add(1, Ordering::Relaxed))
    }

    fn emit(&self, event: NotificationEvent) {
        let _ = self.events_tx.send(event);
        (self.wake)();
    }

    /// Posts or replaces a desktop notification asynchronously.
    pub fn send(&self, notification: Notification) -> NotificationRequestId {
        let request = self.alloc_request();
        if sanitize_plain_text(&notification.summary).trim().is_empty()
            && sanitize_plain_body(&notification.body).trim().is_empty()
        {
            self.emit(NotificationEvent {
                id: request,
                outcome: NotificationOutcome::Sent(Err(ServiceError::InvalidInput {
                    service: "notifications",
                    reason: String::from("notification summary and body are both empty"),
                })),
            });
            return request;
        }
        if let Err(err) = self.send_command(Command::Send {
            request,
            notification,
        }) {
            self.emit(NotificationEvent {
                id: request,
                outcome: NotificationOutcome::Sent(Err(err)),
            });
        }
        request
    }

    /// Dismisses a previously posted notification asynchronously.
    pub fn close(&self, id: NotificationId) -> NotificationRequestId {
        let request = self.alloc_request();
        if let Err(err) = self.send_command(Command::Close { request, id }) {
            self.emit(NotificationEvent {
                id: request,
                outcome: NotificationOutcome::Closed(Err(err)),
            });
        }
        request
    }

    /// Drains all completed notification events without blocking.
    pub fn drain_events(&self) -> Vec<NotificationEvent> {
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

impl Drop for NotificationService {
    fn drop(&mut self) {
        let previous = self.worker.lock().map_or(WorkerState::Closed, |mut state| {
            std::mem::replace(&mut *state, WorkerState::Closed)
        });
        if let WorkerState::Running(running) = previous {
            let _ = running.commands.send(Command::Shutdown);
            // Do not block the event loop if a D-Bus or OS notification call is still in flight.
            let _ = running.handle;
        }
    }
}

fn spawn_worker<B: NotificationBackend>(
    mut backend: B,
    worker_tx: mpsc::Sender<NotificationEvent>,
    worker_wake: WakeFn,
) -> Result<RunningWorker, String> {
    let (commands, cmd_rx) = mpsc::channel();
    let signals = commands.clone();
    let handle = thread::Builder::new()
        .name(String::from("notifications"))
        .spawn(move || {
            backend.listen(Arc::new(move |signal| {
                let _ = signals.send(Command::Signal(signal));
            }));
            let mut posted = Posted::default();
            let emit = |id, outcome| {
                let _ = worker_tx.send(NotificationEvent { id, outcome });
                worker_wake();
            };
            while let Ok(command) = cmd_rx.recv() {
                match command {
                    Command::Send {
                        request,
                        notification,
                    } => {
                        let sent = backend.send(notification);
                        let dropped = sent
                            .as_ref()
                            .map_or_else(|_| Vec::new(), |id| posted.post(*id, request));
                        emit(request, NotificationOutcome::Sent(sent));
                        for request in dropped {
                            emit(request, NotificationOutcome::Dismissed);
                        }
                    }
                    Command::Close { request, id } => {
                        emit(request, NotificationOutcome::Closed(backend.close(id)));
                    }
                    Command::Signal(Signal::Clicked(id, token)) => {
                        if let Some(request) = posted.take(id) {
                            emit(request, NotificationOutcome::Clicked(token));
                        }
                    }
                    Command::Signal(Signal::Closed(id)) => {
                        if let Some(request) = posted.take(id) {
                            emit(request, NotificationOutcome::Dismissed);
                        }
                    }
                    Command::Shutdown => break,
                }
            }
        })
        .map_err(|err| format!("could not spawn notification worker thread: {err}"))?;
    Ok(RunningWorker { commands, handle })
}

#[cfg(all(unix, not(target_os = "macos")))]
mod platform {
    use std::collections::HashMap;
    use std::pin::Pin;
    use std::thread::{self, JoinHandle};

    use futures_core::Stream;
    use tui_lipan::host::ActivationToken;
    use zbus::message::Type;
    use zbus::wire::Variant;
    use zbus::{Connection, MatchRule, MessageStream, Proxy};

    use super::{
        Notification, NotificationBackend, NotificationId, NotificationTimeout,
        NotificationUrgency, Signal, Signals, format_freedesktop_body, sanitize_plain_text,
    };
    use crate::services::ServiceError;

    /// The action a server invokes when the notification itself is clicked.
    const DEFAULT_ACTION: &str = "default";

    const NOTIFY_SERVICE: &str = "org.freedesktop.Notifications";
    const NOTIFY_PATH: &str = "/org/freedesktop/Notifications";
    const NOTIFY_INTERFACE: &str = "org.freedesktop.Notifications";

    pub(super) struct PlatformBackend {
        app_name: String,
        connection: Option<Connection>,
        /// Cached `body-markup` capability for the active D-Bus connection.
        /// `None` means not queried yet; an unknown/failing answer defaults to `true`.
        body_markup: Option<bool>,
        signals: Option<Signals>,
        /// Reads the server's signals on the active connection.
        listener: Option<JoinHandle<()>>,
    }

    impl PlatformBackend {
        pub(super) fn new(app_name: String, _app_id: Option<&str>) -> Self {
            Self {
                app_name,
                connection: None,
                body_markup: None,
                signals: None,
                listener: None,
            }
        }

        /// After a failed request: ask the server's capabilities again, as another server may
        /// answer next, and reconnect next time if the bus connection itself went away. A server
        /// that is missing from a live bus keeps the connection and its listener.
        fn recover(&mut self) {
            self.body_markup = None;
            if self.connection.as_ref().is_some_and(Connection::is_closed) {
                self.disconnect();
            }
        }

        /// Close the connection and join its listener. The listener's stream holds the
        /// connection open, and ends only once it is closed.
        fn disconnect(&mut self) {
            self.body_markup = None;
            if let Some(connection) = self.connection.take() {
                let _ = zbus::block_on(connection.close());
            }
            if let Some(listener) = self.listener.take() {
                let _ = listener.join();
            }
        }

        /// Listen on `conn` before a notification is sent on it: some servers send their signals
        /// to the sender's connection alone.
        async fn ensure_listener(&mut self, conn: &Connection) {
            let Some(signals) = self.signals.clone() else {
                return;
            };
            if self
                .listener
                .as_ref()
                .is_some_and(|listener| !listener.is_finished())
            {
                return;
            }
            let Ok(rule) = MatchRule::builder()
                .msg_type(Type::Signal)
                .interface(NOTIFY_INTERFACE)
                .path(NOTIFY_PATH)
                .build()
            else {
                return;
            };
            let Ok(stream) = MessageStream::for_match_rule(rule, conn, None).await else {
                return;
            };
            self.listener = thread::Builder::new()
                .name(String::from("notification-signals"))
                .spawn(move || listen(stream, &signals))
                .ok();
        }

        async fn ensure_connection(&mut self) -> Result<&Connection, ServiceError> {
            if self.connection.is_none() {
                let conn = Connection::session()
                    .await
                    .map_err(|err| dbus_failed(&err))?;
                self.connection = Some(conn);
                self.body_markup = None;
            }
            self.connection
                .as_ref()
                .ok_or_else(|| ServiceError::Failed {
                    service: "notifications",
                    detail: String::from("D-Bus session connection unavailable"),
                })
        }

        /// The connection, and whether its listener runs.
        #[cfg(test)]
        pub(super) fn state(&self) -> (Option<&Connection>, bool) {
            let listening = self
                .listener
                .as_ref()
                .is_some_and(|listener| !listener.is_finished());
            (self.connection.as_ref(), listening)
        }

        async fn supports_body_markup(&mut self, proxy: &Proxy<'_>) -> bool {
            if let Some(supported) = self.body_markup {
                return supported;
            }
            // Query once per connection. If the server does not implement GetCapabilities or
            // fails, assume markup may be interpreted and escape untrusted text defensively.
            let supported = match proxy
                .call::<_, _, Vec<String>>("GetCapabilities", &())
                .await
            {
                Ok(capabilities) => capabilities.iter().any(|cap| cap == "body-markup"),
                Err(_) => true,
            };
            self.body_markup = Some(supported);
            supported
        }
    }

    impl Drop for PlatformBackend {
        fn drop(&mut self) {
            self.disconnect();
        }
    }

    impl NotificationBackend for PlatformBackend {
        fn listen(&mut self, signals: Signals) {
            self.signals = Some(signals);
        }

        fn send(&mut self, notification: Notification) -> Result<NotificationId, ServiceError> {
            let app_name = self.app_name.clone();
            let replaces_id = notification.replaces.map_or(0, |id| id.0);
            let summary = sanitize_plain_text(&notification.summary);
            let raw_body = notification.body;
            let urgency: u8 = match notification.urgency {
                NotificationUrgency::Low => 0,
                NotificationUrgency::Normal => 1,
                NotificationUrgency::Critical => 2,
            };
            let timeout_ms: i32 = match notification.timeout {
                NotificationTimeout::Default => -1,
                NotificationTimeout::Never => 0,
                NotificationTimeout::Millis(ms) => i32::try_from(ms.max(1)).unwrap_or(i32::MAX),
            };

            let result = zbus::block_on(async {
                let conn = self.ensure_connection().await?.clone();
                let proxy = Proxy::new(&conn, NOTIFY_SERVICE, NOTIFY_PATH, NOTIFY_INTERFACE)
                    .await
                    .map_err(|err| dbus_failed(&err))?;
                let supports_markup = self.supports_body_markup(&proxy).await;
                let body = format_freedesktop_body(&raw_body, supports_markup);
                self.ensure_listener(&conn).await;
                let actions = if self.listener.is_some() {
                    vec![DEFAULT_ACTION, "Open"]
                } else {
                    Vec::new()
                };
                let mut hints: HashMap<&str, Variant<'_>> = HashMap::with_capacity(1);
                hints.insert("urgency", Variant::U8(urgency));
                let assigned: u32 = proxy
                    .call(
                        "Notify",
                        &(
                            app_name.as_str(),
                            replaces_id,
                            "",
                            summary.as_str(),
                            body.as_str(),
                            actions,
                            hints,
                            timeout_ms,
                        ),
                    )
                    .await
                    .map_err(|err| dbus_failed(&err))?;
                Ok(NotificationId(assigned))
            });
            if result.is_err() {
                self.recover();
            }
            result
        }

        fn close(&mut self, id: NotificationId) -> Result<(), ServiceError> {
            let result = zbus::block_on(async {
                let conn = self.ensure_connection().await?;
                let proxy = Proxy::new(conn, NOTIFY_SERVICE, NOTIFY_PATH, NOTIFY_INTERFACE)
                    .await
                    .map_err(|err| dbus_failed(&err))?;
                proxy
                    .call::<_, _, ()>("CloseNotification", &(id.0,))
                    .await
                    .map_err(|err| dbus_failed(&err))
            });
            if result.is_err() {
                self.recover();
            }
            result
        }
    }

    /// Report clicks and closes until the connection goes away. A server sends a click's
    /// activation token just before the click itself.
    fn listen(mut stream: MessageStream, signals: &Signals) {
        let mut tokens: HashMap<u32, String> = HashMap::new();
        zbus::block_on(async {
            while let Some(Ok(message)) =
                std::future::poll_fn(|cx| Pin::new(&mut stream).poll_next(cx)).await
            {
                let header = message.header();
                let Some(member) = header.member() else {
                    continue;
                };
                let body = message.body();
                match member.as_str() {
                    "ActivationToken" => {
                        if let Ok((id, token)) = body.deserialize::<(u32, String)>() {
                            if tokens.len() >= super::FOLLOWED {
                                tokens.clear();
                            }
                            tokens.insert(id, token);
                        }
                    }
                    "ActionInvoked" => {
                        if let Ok((id, action)) = body.deserialize::<(u32, String)>()
                            && action == DEFAULT_ACTION
                        {
                            let token = tokens.remove(&id).map(ActivationToken::new);
                            signals(Signal::Clicked(NotificationId(id), token));
                        }
                    }
                    "NotificationClosed" => {
                        if let Ok((id, _reason)) = body.deserialize::<(u32, u32)>() {
                            tokens.remove(&id);
                            signals(Signal::Closed(NotificationId(id)));
                        }
                    }
                    _ => {}
                }
            }
        });
    }

    fn dbus_failed(err: &zbus::Error) -> ServiceError {
        ServiceError::Failed {
            service: "notifications",
            detail: err.to_string(),
        }
    }
}

#[cfg(target_os = "macos")]
mod macos;

#[cfg(target_os = "macos")]
mod platform {
    use std::sync::mpsc;
    use std::time::Duration;

    use block2::RcBlock;
    use objc2_foundation::{NSArray, NSBundle, NSError, NSString};
    use objc2_user_notifications::{
        UNAuthorizationOptions, UNMutableNotificationContent, UNNotificationInterruptionLevel,
        UNNotificationRequest, UNNotificationSound, UNUserNotificationCenter,
    };

    use super::macos::identifier_for;
    use super::{
        Notification, NotificationBackend, NotificationId, NotificationUrgency, Signals,
        sanitize_plain_text,
    };
    use crate::services::ServiceError;

    const AUTH_TIMEOUT: Duration = Duration::from_secs(30);
    const DELIVERY_TIMEOUT: Duration = Duration::from_secs(5);

    pub(super) struct PlatformBackend {
        next_id: u32,
        authorized: bool,
    }

    impl PlatformBackend {
        pub(super) fn new(_app_name: String, _app_id: Option<&str>) -> Self {
            Self {
                next_id: 1,
                authorized: false,
            }
        }

        fn alloc_id(&mut self, replaces: Option<NotificationId>) -> NotificationId {
            if let Some(id) = replaces {
                return id;
            }
            let id = self.next_id;
            self.next_id = self.next_id.wrapping_add(1).max(1);
            NotificationId(id)
        }

        fn ensure_authorized(
            &mut self,
            center: &UNUserNotificationCenter,
        ) -> Result<(), ServiceError> {
            if self.authorized {
                return Ok(());
            }
            let (tx, rx) = mpsc::channel();
            let options = UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound;
            let block = RcBlock::new(move |granted: objc2::runtime::Bool, err: *mut NSError| {
                let ok = granted.as_bool() && err.is_null();
                let _ = tx.send(ok);
            });
            center.requestAuthorizationWithOptions_completionHandler(options, &block);
            match rx.recv_timeout(AUTH_TIMEOUT) {
                Ok(true) => {
                    self.authorized = true;
                    Ok(())
                }
                Ok(false) => Err(ServiceError::Failed {
                    service: "notifications",
                    detail: String::from("notification permission was denied by macOS"),
                }),
                Err(_) => Err(ServiceError::TimedOut {
                    service: "notifications",
                }),
            }
        }
    }

    fn has_app_bundle() -> bool {
        NSBundle::mainBundle().bundleIdentifier().is_some()
    }

    impl NotificationBackend for PlatformBackend {
        fn listen(&mut self, signals: Signals) {
            if has_app_bundle() {
                super::macos::listen(
                    &UNUserNotificationCenter::currentNotificationCenter(),
                    signals,
                );
            }
        }

        fn send(&mut self, notification: Notification) -> Result<NotificationId, ServiceError> {
            if !has_app_bundle() {
                return Err(ServiceError::Unsupported {
                    service: "notifications",
                });
            }
            let center = UNUserNotificationCenter::currentNotificationCenter();
            self.ensure_authorized(&center)?;

            let id = self.alloc_id(notification.replaces);
            let content = UNMutableNotificationContent::new();
            content.setTitle(&NSString::from_str(&sanitize_plain_text(
                &notification.summary,
            )));
            // macOS UserNotifications renders plain text, not HTML/XML markup.
            content.setBody(&NSString::from_str(&sanitize_plain_text(
                &notification.body,
            )));
            let level = match notification.urgency {
                NotificationUrgency::Low => UNNotificationInterruptionLevel::Passive,
                NotificationUrgency::Normal => UNNotificationInterruptionLevel::Active,
                NotificationUrgency::Critical => UNNotificationInterruptionLevel::TimeSensitive,
            };
            content.setInterruptionLevel(level);
            if notification.urgency != NotificationUrgency::Low {
                let sound = UNNotificationSound::defaultSound();
                content.setSound(Some(&sound));
            }

            let ident = NSString::from_str(&identifier_for(id));
            let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
                &ident, &content, None,
            );

            let (tx, rx) = mpsc::channel();
            let block = RcBlock::new(move |err: *mut NSError| {
                let _ = tx.send(err.is_null());
            });
            center.addNotificationRequest_withCompletionHandler(&request, Some(&block));
            match rx.recv_timeout(DELIVERY_TIMEOUT) {
                Ok(true) => Ok(id),
                Ok(false) => Err(ServiceError::Failed {
                    service: "notifications",
                    detail: String::from("UNUserNotificationCenter rejected notification request"),
                }),
                Err(_) => Err(ServiceError::TimedOut {
                    service: "notifications",
                }),
            }
        }

        fn close(&mut self, id: NotificationId) -> Result<(), ServiceError> {
            if !has_app_bundle() {
                return Err(ServiceError::Unsupported {
                    service: "notifications",
                });
            }
            let center = UNUserNotificationCenter::currentNotificationCenter();
            let ident = NSString::from_str(&identifier_for(id));
            let ids = NSArray::from_slice(&[ident.as_ref()]);
            center.removePendingNotificationRequestsWithIdentifiers(&ids);
            center.removeDeliveredNotificationsWithIdentifiers(&ids);
            Ok(())
        }
    }
}

#[cfg(windows)]
mod windows;

#[cfg(windows)]
mod platform {
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::Foundation::TypedEventHandler;
    use windows::UI::Notifications::{
        ToastDismissalReason, ToastDismissedEventArgs, ToastNotification, ToastNotificationManager,
    };
    use windows::core::{HSTRING, IInspectable, Ref};

    use super::{
        Notification, NotificationBackend, NotificationId, Signal, Signals,
        build_windows_toast_xml, windows_app_id,
    };
    use crate::services::ServiceError;

    const TOAST_GROUP: &str = "tui-lipan";

    pub(super) struct PlatformBackend {
        /// The AUMID toasts are shown under.
        app_id: String,
        /// The name shown on them.
        display_name: String,
        registered: bool,
        next_id: u32,
        signals: Option<Signals>,
    }

    impl PlatformBackend {
        pub(super) fn new(app_name: String, app_id: Option<&str>) -> Self {
            let executable = std::env::current_exe().ok().and_then(|path| {
                path.file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
            });
            let app_id = windows_app_id(app_id, executable.as_deref());
            let display_name = if app_name.trim().is_empty() {
                app_id.clone()
            } else {
                app_name
            };
            Self {
                app_id,
                display_name,
                registered: false,
                next_id: 1,
                signals: None,
            }
        }

        fn alloc_id(&mut self, replaces: Option<NotificationId>) -> NotificationId {
            if let Some(id) = replaces {
                return id;
            }
            let id = self.next_id;
            self.next_id = self.next_id.wrapping_add(1).max(1);
            NotificationId(id)
        }
    }

    fn tag_for(id: NotificationId) -> HSTRING {
        HSTRING::from(format!("n{}", id.0))
    }

    fn win_failed(err: &windows::core::Error) -> ServiceError {
        ServiceError::Failed {
            service: "notifications",
            detail: err.to_string(),
        }
    }

    /// Report a click on `toast` or its going away through `signals`, while the app runs. One that
    /// timed out waits in the notification center, where it can still be clicked.
    fn follow(
        toast: &ToastNotification,
        id: NotificationId,
        signals: &Signals,
    ) -> windows::core::Result<()> {
        let clicked = signals.clone();
        toast.Activated(&TypedEventHandler::new(
            move |_: Ref<ToastNotification>, _: Ref<IInspectable>| {
                clicked(Signal::Clicked(id, None));
                Ok(())
            },
        ))?;
        let closed = signals.clone();
        toast.Dismissed(&TypedEventHandler::new(
            move |_: Ref<ToastNotification>, args: Ref<ToastDismissedEventArgs>| {
                let reason = args.ok().ok().and_then(|args| args.Reason().ok());
                if reason != Some(ToastDismissalReason::TimedOut) {
                    closed(Signal::Closed(id));
                }
                Ok(())
            },
        ))?;
        Ok(())
    }

    impl NotificationBackend for PlatformBackend {
        fn listen(&mut self, signals: Signals) {
            self.signals = Some(signals);
        }

        fn send(&mut self, notification: Notification) -> Result<NotificationId, ServiceError> {
            if !self.registered {
                super::windows::register(&self.app_id, &self.display_name)
                    .map_err(|err| win_failed(&err))?;
                self.registered = true;
            }
            let id = self.alloc_id(notification.replaces);
            let xml_text = build_windows_toast_xml(&notification);
            let xml = XmlDocument::new().map_err(|err| win_failed(&err))?;
            xml.LoadXml(&HSTRING::from(xml_text))
                .map_err(|err| win_failed(&err))?;

            let toast =
                ToastNotification::CreateToastNotification(&xml).map_err(|err| win_failed(&err))?;
            toast.SetTag(&tag_for(id)).map_err(|err| win_failed(&err))?;
            toast
                .SetGroup(&HSTRING::from(TOAST_GROUP))
                .map_err(|err| win_failed(&err))?;
            if let Some(signals) = &self.signals {
                follow(&toast, id, signals).map_err(|err| win_failed(&err))?;
            }

            let notifier =
                ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(&self.app_id))
                    .map_err(|err| win_failed(&err))?;
            notifier.Show(&toast).map_err(|err| win_failed(&err))?;
            Ok(id)
        }

        fn close(&mut self, id: NotificationId) -> Result<(), ServiceError> {
            let history = ToastNotificationManager::History().map_err(|err| win_failed(&err))?;
            history
                .RemoveGroupedTagWithId(
                    &tag_for(id),
                    &HSTRING::from(TOAST_GROUP),
                    &HSTRING::from(&self.app_id),
                )
                .map_err(|err| win_failed(&err))
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod platform {
    use super::{Notification, NotificationBackend, NotificationId};
    use crate::services::ServiceError;

    pub(super) struct PlatformBackend;

    impl PlatformBackend {
        pub(super) fn new(_app_name: String, _app_id: Option<&str>) -> Self {
            Self
        }
    }

    impl NotificationBackend for PlatformBackend {
        fn listen(&mut self, _signals: super::Signals) {}

        fn send(&mut self, _notification: Notification) -> Result<NotificationId, ServiceError> {
            Err(ServiceError::Unsupported {
                service: "notifications",
            })
        }

        fn close(&mut self, _id: NotificationId) -> Result<(), ServiceError> {
            Err(ServiceError::Unsupported {
                service: "notifications",
            })
        }
    }
}

use platform::PlatformBackend;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Condvar;

    #[test]
    fn escapes_untrusted_markup_and_strips_control_characters() {
        let raw = "<a href=\"http://evil\">R&D 'alert'</a>\x00\x07\nline\t2";
        assert_eq!(
            format_freedesktop_body(raw, true),
            "&lt;a href=&quot;http://evil&quot;&gt;R&amp;D &apos;alert&apos;&lt;/a&gt;\nline\t2"
        );
        assert_eq!(
            format_freedesktop_body(raw, false),
            "<a href=\"http://evil\">R&D 'alert'</a>\nline\t2"
        );
        assert_eq!(sanitize_plain_text("Build\ndone\t\x00\x1b"), "Build done ");
    }

    #[test]
    fn names_windows_toasts_after_the_app_id_or_else_the_executable() {
        assert_eq!(
            windows_app_id(Some("dev.rozi.desktop"), Some("rozi")),
            "dev.rozi.desktop"
        );
        assert_eq!(
            windows_app_id(Some(" my app\\x "), None),
            "my-app-x",
            "an AUMID holds no whitespace, and a registry key name no backslash"
        );
        assert_eq!(windows_app_id(Some(" "), Some("rozi")), "rozi");
        assert_eq!(windows_app_id(None, None), "tui-lipan-desktop");
        assert_eq!(windows_app_id(Some(&"a".repeat(200)), None).len(), 128);
    }

    #[test]
    fn builds_escaped_windows_toast_xml_for_urgency_and_timeout() {
        let xml = build_windows_toast_xml(&Notification {
            summary: String::from("A & B"),
            body: String::from("<b>untrusted</b>"),
            urgency: NotificationUrgency::Critical,
            timeout: NotificationTimeout::Never,
            replaces: None,
        });
        assert_eq!(
            xml,
            "<toast duration=\"long\" scenario=\"reminder\"><visual><binding template=\"ToastGeneric\"><text>A &amp; B</text><text>&lt;b&gt;untrusted&lt;/b&gt;</text></binding></visual></toast>"
        );

        let silent = build_windows_toast_xml(&Notification {
            summary: String::from("Quiet"),
            body: String::new(),
            urgency: NotificationUrgency::Low,
            timeout: NotificationTimeout::Millis(3_000),
            replaces: None,
        });
        assert_eq!(
            silent,
            "<toast duration=\"short\"><visual><binding template=\"ToastGeneric\"><text>Quiet</text></binding></visual><audio silent=\"true\"/></toast>"
        );
    }

    struct FakeBackend {
        next_id: u32,
        last_sent: Option<Notification>,
        closed: Vec<NotificationId>,
        signals: Arc<Mutex<Option<Signals>>>,
    }

    impl NotificationBackend for FakeBackend {
        fn listen(&mut self, signals: Signals) {
            *self.signals.lock().expect("lock") = Some(signals);
        }

        fn send(&mut self, notification: Notification) -> Result<NotificationId, ServiceError> {
            let id = notification.replaces.unwrap_or_else(|| {
                let id = NotificationId(self.next_id);
                self.next_id += 1;
                id
            });
            self.last_sent = Some(notification);
            Ok(id)
        }

        fn close(&mut self, id: NotificationId) -> Result<(), ServiceError> {
            self.closed.push(id);
            Ok(())
        }
    }

    #[test]
    fn dispatches_send_replace_close_and_validation_via_waker() {
        let fake = Fake::new();
        let service = &fake.service;
        let wait_event = || fake.wait();

        // Empty notification is rejected immediately without starting the worker thread.
        assert!(matches!(
            *service.worker.lock().expect("lock"),
            WorkerState::Idle(_)
        ));
        let bad = service.send(Notification {
            summary: String::from(" \n "),
            body: String::from("\x00"),
            urgency: NotificationUrgency::Normal,
            timeout: NotificationTimeout::Default,
            replaces: None,
        });
        assert!(matches!(
            wait_event(),
            NotificationEvent {
                id,
                outcome: NotificationOutcome::Sent(Err(ServiceError::InvalidInput { .. })),
            } if id == bad
        ));
        assert!(matches!(
            *service.worker.lock().expect("lock"),
            WorkerState::Idle(_)
        ));

        let req1 = service.send(Notification {
            summary: String::from("Build"),
            body: String::from("Done"),
            urgency: NotificationUrgency::Normal,
            timeout: NotificationTimeout::Default,
            replaces: None,
        });
        assert_eq!(
            wait_event(),
            NotificationEvent {
                id: req1,
                outcome: NotificationOutcome::Sent(Ok(NotificationId(10))),
            }
        );

        let req2 = service.send(Notification {
            summary: String::from("Build"),
            body: String::from("Updated"),
            urgency: NotificationUrgency::Critical,
            timeout: NotificationTimeout::Millis(5_000),
            replaces: Some(NotificationId(10)),
        });
        assert_eq!(
            wait_event(),
            NotificationEvent {
                id: req2,
                outcome: NotificationOutcome::Sent(Ok(NotificationId(10))),
            }
        );
        assert_eq!(
            wait_event(),
            NotificationEvent {
                id: req1,
                outcome: NotificationOutcome::Dismissed,
            },
            "the replaced notification is no longer followed"
        );

        let req3 = service.close(NotificationId(10));
        assert_eq!(
            wait_event(),
            NotificationEvent {
                id: req3,
                outcome: NotificationOutcome::Closed(Ok(())),
            }
        );
    }

    #[test]
    fn a_click_reaches_the_request_that_posted_the_notification_once() {
        let fake = Fake::new();
        let posted = fake.service.send(Notification {
            summary: String::from("Agent"),
            body: String::from("Waiting"),
            urgency: NotificationUrgency::Normal,
            timeout: NotificationTimeout::Default,
            replaces: None,
        });
        assert!(matches!(
            fake.wait(),
            NotificationEvent { id, outcome: NotificationOutcome::Sent(Ok(NotificationId(10))) }
                if id == posted
        ));

        // The platform reports by notification, and may report it again or close it after.
        let token = ActivationToken::new(String::from("clicked"));
        fake.report(Signal::Clicked(NotificationId(99), None));
        fake.report(Signal::Clicked(NotificationId(10), Some(token.clone())));
        fake.report(Signal::Clicked(NotificationId(10), None));
        fake.report(Signal::Closed(NotificationId(10)));
        let closed = fake.service.close(NotificationId(10));
        assert_eq!(
            fake.wait(),
            NotificationEvent {
                id: posted,
                outcome: NotificationOutcome::Clicked(Some(token)),
            }
        );
        assert!(matches!(
            fake.wait(),
            NotificationEvent { id, outcome: NotificationOutcome::Closed(Ok(())) } if id == closed
        ));
    }

    /// A service over [`FakeBackend`], numbering notifications from 10.
    struct Fake {
        service: NotificationService,
        platform: Arc<Mutex<Option<Signals>>>,
        woken: Arc<(Mutex<usize>, Condvar)>,
        queued: std::cell::RefCell<std::collections::VecDeque<NotificationEvent>>,
    }

    impl Fake {
        fn new() -> Self {
            let woken = Arc::new((Mutex::new(0usize), Condvar::new()));
            let wake = Arc::clone(&woken);
            let platform: Arc<Mutex<Option<Signals>>> = Arc::default();
            let service = NotificationService::from_backend(
                FakeBackend {
                    next_id: 10,
                    last_sent: None,
                    closed: Vec::new(),
                    signals: Arc::clone(&platform),
                },
                Arc::new(move || {
                    let mut count = wake.0.lock().expect("lock");
                    *count += 1;
                    wake.1.notify_all();
                }),
            );
            Self {
                service,
                platform,
                woken,
                queued: std::cell::RefCell::default(),
            }
        }

        /// The next event, in the order the service sent them.
        fn wait(&self) -> NotificationEvent {
            let mut seen = *self.woken.0.lock().expect("lock");
            loop {
                self.queued.borrow_mut().extend(self.service.drain_events());
                if let Some(event) = self.queued.borrow_mut().pop_front() {
                    return event;
                }
                let guard = self.woken.0.lock().expect("lock");
                let guard = self
                    .woken
                    .1
                    .wait_while(guard, |count| *count == seen)
                    .expect("condvar");
                seen = *guard;
            }
        }

        /// What the platform tells of a notification it shows.
        fn report(&self, signal: Signal) {
            let platform = self.platform.lock().expect("lock");
            (platform.as_ref().expect("the worker listens"))(signal);
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    #[ignore = "requires an isolated dbus-run-session; set TUI_LIPAN_ISOLATED_DBUS_TEST=1"]
    fn live_isolated_dbus_notifications_verify_failure_and_delivery() {
        assert_eq!(
            std::env::var("TUI_LIPAN_ISOLATED_DBUS_TEST").as_deref(),
            Ok("1"),
            "refusing to touch a live desktop D-Bus session"
        );
        assert!(
            std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some(),
            "isolated D-Bus session (DBUS_SESSION_BUS_ADDRESS) is missing"
        );
        let signal = Arc::new((Mutex::new(0usize), Condvar::new()));
        let signal_wake = Arc::clone(&signal);
        let service = NotificationService::from_backend(
            PlatformBackend::new(String::from("tui-lipan-test"), None),
            Arc::new(move || {
                let mut count = signal_wake.0.lock().expect("lock");
                *count += 1;
                signal_wake.1.notify_all();
            }),
        );

        let wait_event = || -> NotificationEvent {
            let mut seen = *signal.0.lock().expect("lock");
            loop {
                if let Some(event) = service.drain_events().into_iter().next() {
                    return event;
                }
                let guard = signal.0.lock().expect("lock");
                let guard = signal
                    .1
                    .wait_while(guard, |count| *count == seen)
                    .expect("condvar");
                seen = *guard;
            }
        };

        let expect_daemon = std::env::var("TUI_LIPAN_EXPECT_DAEMON").as_deref() == Ok("1");
        let req = service.send(Notification {
            summary: String::from("R&D Alert"),
            body: String::from("<b>untrusted & raw</b>"),
            urgency: NotificationUrgency::Critical,
            timeout: NotificationTimeout::Millis(4_200),
            replaces: None,
        });
        let first = wait_event();
        assert_eq!(first.id, req);

        if expect_daemon {
            let NotificationOutcome::Sent(Ok(id)) = first.outcome else {
                panic!("expected daemon to accept notification, got {first:?}");
            };
            let req2 = service.send(Notification {
                summary: String::from("Replaced"),
                body: String::from("plain"),
                urgency: NotificationUrgency::Low,
                timeout: NotificationTimeout::Never,
                replaces: Some(id),
            });
            assert_eq!(
                wait_event(),
                NotificationEvent {
                    id: req2,
                    outcome: NotificationOutcome::Sent(Ok(id)),
                }
            );
            let close_req = service.close(id);
            assert_eq!(
                wait_event(),
                NotificationEvent {
                    id: close_req,
                    outcome: NotificationOutcome::Closed(Ok(())),
                }
            );
        } else {
            assert!(
                matches!(
                    first.outcome,
                    NotificationOutcome::Sent(Err(ServiceError::Failed { .. }))
                ),
                "expected failure without a notification daemon, got {first:?}"
            );
            failed_sends_keep_one_listener();
        }
    }

    /// A bus without a server keeps one connection and one listener however many sends fail,
    /// and dropping the backend closes the connection, which ends the listener it joins.
    #[cfg(all(unix, not(target_os = "macos")))]
    fn failed_sends_keep_one_listener() {
        let mut backend = PlatformBackend::new(String::from("tui-lipan-test"), None);
        backend.listen(Arc::new(|_| {}));
        let mut first = None;
        for _ in 0..8 {
            let sent = backend.send(Notification {
                summary: String::from("again"),
                body: String::new(),
                urgency: NotificationUrgency::Normal,
                timeout: NotificationTimeout::Default,
                replaces: None,
            });
            assert!(sent.is_err());
            let (connection, listening) = backend.state();
            let connection = connection.expect("the bus is live").clone();
            assert!(listening);
            let first = first.get_or_insert_with(|| connection.clone());
            assert_eq!(connection.unique_name(), first.unique_name());
        }
        drop(backend);
        assert!(first.expect("sent").is_closed());
    }
}
