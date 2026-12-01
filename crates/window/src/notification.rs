use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};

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

/// Completion result for an asynchronous notification operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotificationOutcome {
    Sent(Result<NotificationId, ServiceError>),
    Closed(Result<(), ServiceError>),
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

type WakeFn = Arc<dyn Fn() + Send + Sync>;

trait NotificationBackend: Send + 'static {
    fn send(&mut self, notification: Notification) -> Result<NotificationId, ServiceError>;
    fn close(&mut self, id: NotificationId) -> Result<(), ServiceError>;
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
    /// Creates a notification service using `app_name` as the platform application identifier.
    pub fn new(app_name: impl Into<String>, waker: Waker) -> Self {
        let app_name = sanitize_plain_text(&app_name.into());
        Self::from_backend(
            PlatformBackend::new(app_name),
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
    let handle = thread::Builder::new()
        .name(String::from("notifications"))
        .spawn(move || {
            while let Ok(command) = cmd_rx.recv() {
                match command {
                    Command::Send {
                        request,
                        notification,
                    } => {
                        let outcome = NotificationOutcome::Sent(backend.send(notification));
                        let _ = worker_tx.send(NotificationEvent {
                            id: request,
                            outcome,
                        });
                        worker_wake();
                    }
                    Command::Close { request, id } => {
                        let outcome = NotificationOutcome::Closed(backend.close(id));
                        let _ = worker_tx.send(NotificationEvent {
                            id: request,
                            outcome,
                        });
                        worker_wake();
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

    use zbus::wire::Variant;
    use zbus::{Connection, Proxy};

    use super::{
        Notification, NotificationBackend, NotificationId, NotificationTimeout,
        NotificationUrgency, format_freedesktop_body, sanitize_plain_text,
    };
    use crate::services::ServiceError;

    const NOTIFY_SERVICE: &str = "org.freedesktop.Notifications";
    const NOTIFY_PATH: &str = "/org/freedesktop/Notifications";
    const NOTIFY_INTERFACE: &str = "org.freedesktop.Notifications";

    pub(super) struct PlatformBackend {
        app_name: String,
        connection: Option<Connection>,
        /// Cached `body-markup` capability for the active D-Bus connection.
        /// `None` means not queried yet; an unknown/failing answer defaults to `true`.
        body_markup: Option<bool>,
    }

    impl PlatformBackend {
        pub(super) fn new(app_name: String) -> Self {
            Self {
                app_name,
                connection: None,
                body_markup: None,
            }
        }

        fn reset_connection(&mut self) {
            self.connection = None;
            self.body_markup = None;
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

    impl NotificationBackend for PlatformBackend {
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
                let actions: Vec<&str> = Vec::new();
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
                // Reconnect and re-query capabilities on the next request if the bus restarted.
                self.reset_connection();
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
                self.reset_connection();
            }
            result
        }
    }

    fn dbus_failed(err: &zbus::Error) -> ServiceError {
        ServiceError::Failed {
            service: "notifications",
            detail: err.to_string(),
        }
    }
}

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

    use super::{
        Notification, NotificationBackend, NotificationId, NotificationUrgency, sanitize_plain_text,
    };
    use crate::services::ServiceError;

    const AUTH_TIMEOUT: Duration = Duration::from_secs(30);
    const DELIVERY_TIMEOUT: Duration = Duration::from_secs(5);

    pub(super) struct PlatformBackend {
        next_id: u32,
        authorized: bool,
    }

    impl PlatformBackend {
        pub(super) fn new(_app_name: String) -> Self {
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

    fn identifier_for(id: NotificationId) -> String {
        format!("tui-lipan-{}", id.0)
    }

    impl NotificationBackend for PlatformBackend {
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
mod platform {
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
    use windows::core::HSTRING;

    use super::{Notification, NotificationBackend, NotificationId, build_windows_toast_xml};
    use crate::services::ServiceError;

    const TOAST_GROUP: &str = "tui-lipan";

    pub(super) struct PlatformBackend {
        app_id: String,
        next_id: u32,
    }

    impl PlatformBackend {
        pub(super) fn new(app_name: String) -> Self {
            let app_id = if app_name.is_empty() {
                String::from("tui-lipan-desktop")
            } else {
                app_name
            };
            Self { app_id, next_id: 1 }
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

    impl NotificationBackend for PlatformBackend {
        fn send(&mut self, notification: Notification) -> Result<NotificationId, ServiceError> {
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
        pub(super) fn new(_app_name: String) -> Self {
            Self
        }
    }

    impl NotificationBackend for PlatformBackend {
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
    }

    impl NotificationBackend for FakeBackend {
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
        let signal = Arc::new((Mutex::new(0usize), Condvar::new()));
        let signal_wake = Arc::clone(&signal);
        let service = NotificationService::from_backend(
            FakeBackend {
                next_id: 10,
                last_sent: None,
                closed: Vec::new(),
            },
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

        let req3 = service.close(NotificationId(10));
        assert_eq!(
            wait_event(),
            NotificationEvent {
                id: req3,
                outcome: NotificationOutcome::Closed(Ok(())),
            }
        );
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
            PlatformBackend::new(String::from("tui-lipan-test")),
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
        }
    }
}
