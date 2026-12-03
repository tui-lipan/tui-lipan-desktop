#[cfg(unix)]
use std::ffi::OsStr;
#[cfg(unix)]
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
#[cfg(unix)]
use std::time::Duration;

use crate::host::Waker;
use crate::services::ServiceError;

const MAX_URL_BYTES: usize = 8192;

/// How long a Unix URL launcher is observed for immediate failure before reporting hand-off.
///
/// Misconfigured launchers (`xdg-open` exit codes 1–4, missing handler in `/usr/bin/open`) exit
/// within milliseconds, whereas `xdg-open` may remain alive for the browser's entire lifetime.
/// After this grace period, success is reported while a detached reaper thread still reaps it.
#[cfg(unix)]
const LAUNCHER_GRACE: Duration = Duration::from_millis(300);

/// Monotonic identifier correlating a URL-open request with its completion event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct UrlOpenId(pub u64);

/// Completion event for a non-blocking URL-open request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UrlEvent {
    pub id: UrlOpenId,
    pub outcome: Result<(), ServiceError>,
}

/// Validates that `url` is a structurally well-formed URL safe to pass as a single argument.
///
/// Policy (which schemes an application chooses to allow) belongs to `tui-lipan`. This check
/// rejects control characters, whitespace, flag-like strings, missing or malformed schemes, and
/// network schemes without an authority host.
pub fn validate_url(url: &str) -> Result<&str, ServiceError> {
    if url.is_empty() {
        return Err(invalid_url("URL must not be empty"));
    }
    if url.len() > MAX_URL_BYTES {
        return Err(invalid_url("URL exceeds maximum length"));
    }
    if url
        .chars()
        .any(|ch| ch.is_ascii_control() || ch.is_whitespace())
    {
        return Err(invalid_url(
            "URL must not contain whitespace or control characters",
        ));
    }

    let Some((scheme, rest)) = url.split_once(':') else {
        return Err(invalid_url("URL must include a scheme"));
    };
    if !is_valid_scheme(scheme) {
        return Err(invalid_url("URL scheme must follow RFC 3986"));
    }
    if rest.is_empty() {
        return Err(invalid_url("URL must include content after the scheme"));
    }

    if requires_authority(scheme) {
        let Some(after_slashes) = rest.strip_prefix("//") else {
            return Err(invalid_url("network URL must include '//' and a host"));
        };
        let authority = after_slashes
            .split(['/', '?', '#'])
            .next()
            .unwrap_or_default();
        let host = authority
            .rsplit_once('@')
            .map_or(authority, |(_, host)| host);
        if host.is_empty() || host.starts_with(':') {
            return Err(invalid_url("network URL must include a non-empty host"));
        }
    }

    Ok(url)
}

fn is_valid_scheme(scheme: &str) -> bool {
    let mut bytes = scheme.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

fn requires_authority(scheme: &str) -> bool {
    matches!(
        scheme.to_ascii_lowercase().as_str(),
        "http" | "https" | "ftp" | "ftps" | "ssh" | "sftp" | "ws" | "wss"
    )
}

fn invalid_url(reason: &str) -> ServiceError {
    ServiceError::InvalidInput {
        service: "open URL",
        reason: String::from(reason),
    }
}

type WakeFn = Arc<dyn Fn() + Send + Sync>;

/// Launches validated URLs without a shell, never blocks the event loop, and reaps child processes.
///
/// No background threads exist until `open` is called.
pub struct UrlOpener {
    next_id: AtomicU64,
    events_tx: mpsc::Sender<UrlEvent>,
    events_rx: Mutex<mpsc::Receiver<UrlEvent>>,
    wake: WakeFn,
}

impl UrlOpener {
    /// Creates a URL opener that wakes the host event loop through `waker`.
    pub fn new(waker: Waker) -> Self {
        Self::with_wake(Arc::new(move || {
            waker.wake();
        }))
    }

    fn with_wake(wake: WakeFn) -> Self {
        let (events_tx, events_rx) = mpsc::channel();
        Self {
            next_id: AtomicU64::new(1),
            events_tx,
            events_rx: Mutex::new(events_rx),
            wake,
        }
    }

    /// Validates `url` and launches the platform handler off-thread without a shell.
    ///
    /// Returns `Err(ServiceError::InvalidInput)` immediately if `url` is malformed.
    /// Spawn or launch failures are delivered asynchronously as a `UrlEvent`.
    pub fn open(&self, url: &str) -> Result<UrlOpenId, ServiceError> {
        let valid = validate_url(url)?.to_owned();
        Ok(self.spawn_handler(valid, launch_platform_url))
    }

    fn spawn_handler(
        &self,
        url: String,
        launcher: fn(&str) -> Result<(), ServiceError>,
    ) -> UrlOpenId {
        let id = UrlOpenId(self.next_id.fetch_add(1, Ordering::Relaxed));
        let events_tx = self.events_tx.clone();
        let wake = Arc::clone(&self.wake);
        let spawned = thread::Builder::new()
            .name(String::from("url-opener"))
            .spawn(move || {
                let outcome = launcher(&url);
                let _ = events_tx.send(UrlEvent { id, outcome });
                wake();
            });
        if let Err(err) = spawned {
            let _ = self.events_tx.send(UrlEvent {
                id,
                outcome: Err(ServiceError::Failed {
                    service: "open URL",
                    detail: format!("could not spawn URL opener thread: {err}"),
                }),
            });
            (self.wake)();
        }
        id
    }

    /// Drains all completed URL-open events without blocking.
    pub fn drain_events(&self) -> Vec<UrlEvent> {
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

#[cfg(all(unix, not(target_os = "macos")))]
fn launch_platform_url(url: &str) -> Result<(), ServiceError> {
    spawn_detached_and_reap(OsStr::new("xdg-open"), &[OsStr::new(url)], LAUNCHER_GRACE)
}

#[cfg(target_os = "macos")]
fn launch_platform_url(url: &str) -> Result<(), ServiceError> {
    spawn_detached_and_reap(
        OsStr::new("/usr/bin/open"),
        &[OsStr::new(url)],
        LAUNCHER_GRACE,
    )
}

#[cfg(windows)]
fn launch_platform_url(url: &str) -> Result<(), ServiceError> {
    open::that_detached(url).map_err(|err| ServiceError::Failed {
        service: "open URL",
        detail: format!("ShellExecute failed: {err}"),
    })
}

#[cfg(not(any(unix, windows)))]
fn launch_platform_url(_url: &str) -> Result<(), ServiceError> {
    Err(ServiceError::Unsupported {
        service: "open URL",
    })
}

#[cfg(unix)]
fn spawn_detached_and_reap(
    program: &OsStr,
    args: &[&OsStr],
    grace: Duration,
) -> Result<(), ServiceError> {
    use std::os::unix::process::CommandExt as _;

    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // Put the launcher in its own process group so Ctrl+C in a terminal that started our
        // app does not deliver SIGINT to the browser it launches.
        .process_group(0);

    let mut child = command.spawn().map_err(|err| ServiceError::Failed {
        service: "open URL",
        detail: format!("failed to launch {}: {err}", program.to_string_lossy()),
    })?;

    let (status_tx, status_rx) = mpsc::channel();
    if thread::Builder::new()
        .name(String::from("url-reaper"))
        .spawn(move || {
            let _ = status_tx.send(child.wait());
        })
        .is_err()
    {
        return Err(ServiceError::Failed {
            service: "open URL",
            detail: format!(
                "could not spawn reaper thread for {}",
                program.to_string_lossy()
            ),
        });
    }

    match status_rx.recv_timeout(grace) {
        Ok(Ok(status)) if status.success() => Ok(()),
        Ok(Ok(status)) => Err(ServiceError::Failed {
            service: "open URL",
            detail: format!("{} exited with {status}", program.to_string_lossy()),
        }),
        Ok(Err(err)) => Err(ServiceError::Failed {
            service: "open URL",
            detail: format!("failed to wait for {}: {err}", program.to_string_lossy()),
        }),
        // Still running after the grace period: treat as handed off to the browser while the
        // detached reaper thread continues waiting independently of the window lifecycle.
        Err(mpsc::RecvTimeoutError::Timeout) => Ok(()),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(ServiceError::Failed {
            service: "open URL",
            detail: format!(
                "reaper for {} exited unexpectedly",
                program.to_string_lossy()
            ),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::sync::Condvar;
    #[cfg(unix)]
    use std::time::Instant;

    #[test]
    fn validates_well_formed_urls_and_rejects_malformed_or_injectable_inputs() {
        assert_eq!(
            validate_url("https://example.com/path?a=1&b=2#frag"),
            Ok("https://example.com/path?a=1&b=2#frag")
        );
        assert_eq!(
            validate_url("mailto:user@example.com"),
            Ok("mailto:user@example.com")
        );
        assert_eq!(
            validate_url("custom+1.0://workspace/file"),
            Ok("custom+1.0://workspace/file")
        );

        for bad in [
            "",
            "example.com",
            "-flag",
            "--help",
            "/e",
            "1http://example.com",
            "https://",
            "https:///only-path",
            "https://:8080/no-host",
            "https://example.com/with space",
            "https://example.com/\nline",
            "https://example.com/\0nul",
            "mailto:",
        ] {
            assert!(
                matches!(validate_url(bad), Err(ServiceError::InvalidInput { .. })),
                "expected `{bad}` to be rejected"
            );
        }

        let overlong = format!("https://example.com/{}", "a".repeat(MAX_URL_BYTES));
        assert!(matches!(
            validate_url(&overlong),
            Err(ServiceError::InvalidInput { .. })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn spawns_without_shell_reaps_child_and_reports_exit_status() {
        let signal = Arc::new((Mutex::new(0usize), Condvar::new()));
        let signal_wake = Arc::clone(&signal);
        let opener = UrlOpener::with_wake(Arc::new(move || {
            let mut count = signal_wake.0.lock().expect("lock");
            *count += 1;
            signal_wake.1.notify_all();
        }));

        let wait_event = |opener: &UrlOpener| -> UrlEvent {
            let mut seen = *signal.0.lock().expect("lock");
            loop {
                if let Some(event) = opener.drain_events().into_iter().next() {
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

        // Pass shell metacharacters inside a valid URL to a non-shell binary (`true` / `false`).
        let url = String::from("https://example.com/?a=1&b=$(id);`uname`");
        let ok_id = opener.spawn_handler(url.clone(), |u| {
            spawn_detached_and_reap(OsStr::new("true"), &[OsStr::new(u)], LAUNCHER_GRACE)
        });
        assert_eq!(
            wait_event(&opener),
            UrlEvent {
                id: ok_id,
                outcome: Ok(()),
            }
        );

        let fail_id = opener.spawn_handler(url, |u| {
            spawn_detached_and_reap(OsStr::new("false"), &[OsStr::new(u)], LAUNCHER_GRACE)
        });
        let fail_event = wait_event(&opener);
        assert_eq!(fail_event.id, fail_id);
        assert!(matches!(
            fail_event.outcome,
            Err(ServiceError::Failed { .. })
        ));

        // A long-lived launcher (like xdg-open waiting on a browser) reports success once it
        // outlives the grace period, without blocking the outcome or window teardown.
        let started = Instant::now();
        let slow_id = opener.spawn_handler(String::from("0.25"), |duration| {
            spawn_detached_and_reap(
                OsStr::new("sleep"),
                &[OsStr::new(duration)],
                Duration::from_millis(30),
            )
        });
        assert_eq!(
            wait_event(&opener),
            UrlEvent {
                id: slow_id,
                outcome: Ok(()),
            }
        );
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "long-lived launcher should report success at grace deadline, not wait for exit"
        );
    }
}
