use crate::services::ColorScheme;

/// A decoded XDG Desktop Portal `color-scheme` update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SchemeUpdate(pub(crate) Option<ColorScheme>);

/// Translates the XDG Desktop Portal `org.freedesktop.appearance` `color-scheme` value.
///
/// Per the portal spec: 0 = no preference, 1 = prefer dark, 2 = prefer light.
/// Any other value is reserved for future extensions and treated as no preference.
#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
pub(crate) fn portal_color_scheme(value: u32) -> Option<ColorScheme> {
    match value {
        1 => Some(ColorScheme::Dark),
        2 => Some(ColorScheme::Light),
        _ => None,
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod portal {
    use std::future::poll_fn;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::task::{Poll, Waker as TaskWaker};
    use std::thread::{self, JoinHandle};

    use zbus::export::futures_core::Stream;
    use zbus::wire::Variant;
    use zbus::{Connection, OwnedVariant, Proxy};

    use super::{SchemeUpdate, portal_color_scheme};
    use crate::host::Waker;

    const PORTAL_SERVICE: &str = "org.freedesktop.portal.Desktop";
    const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
    const SETTINGS_INTERFACE: &str = "org.freedesktop.portal.Settings";
    const APPEARANCE_NAMESPACE: &str = "org.freedesktop.appearance";
    const COLOR_SCHEME_KEY: &str = "color-scheme";

    struct StopSignal {
        stopped: AtomicBool,
        waker: Mutex<Option<TaskWaker>>,
    }

    impl StopSignal {
        fn new() -> Self {
            Self {
                stopped: AtomicBool::new(false),
                waker: Mutex::new(None),
            }
        }

        fn is_stopped(&self) -> bool {
            self.stopped.load(Ordering::Acquire)
        }

        fn register(&self, waker: &TaskWaker) {
            if let Ok(mut slot) = self.waker.lock() {
                *slot = Some(waker.clone());
            }
        }

        fn stop(&self) {
            self.stopped.store(true, Ordering::Release);
            if let Ok(mut slot) = self.waker.lock()
                && let Some(waker) = slot.take()
            {
                waker.wake();
            }
        }
    }

    /// Watches `org.freedesktop.portal.Settings` off-thread so D-Bus never blocks the event loop.
    pub(crate) struct ColorSchemeWatcher {
        rx: mpsc::Receiver<SchemeUpdate>,
        stop: Arc<StopSignal>,
        thread: Option<JoinHandle<()>>,
    }

    impl ColorSchemeWatcher {
        pub(crate) fn start(waker: Waker) -> Self {
            let (tx, rx) = mpsc::channel();
            let stop = Arc::new(StopSignal::new());
            let stop_thread = Arc::clone(&stop);
            let thread = thread::Builder::new()
                .name(String::from("color-scheme-watcher"))
                .spawn(move || {
                    let _ = zbus::block_on(watch_portal(tx, waker, stop_thread));
                })
                .ok();
            Self { rx, stop, thread }
        }

        /// Returns the latest color scheme update received from the portal, if any.
        pub(crate) fn poll_latest(&self) -> Option<SchemeUpdate> {
            let mut latest = None;
            while let Ok(value) = self.rx.try_recv() {
                latest = Some(value);
            }
            latest
        }
    }

    impl Drop for ColorSchemeWatcher {
        fn drop(&mut self) {
            self.stop.stop();
            // Do not join synchronously on the event-loop thread if D-Bus is still connecting;
            // the detached thread exits as soon as its current future resolves or yields.
            let _ = self.thread.take();
        }
    }

    async fn watch_portal(
        tx: mpsc::Sender<SchemeUpdate>,
        waker: Waker,
        stop: Arc<StopSignal>,
    ) -> zbus::Result<()> {
        if stop.is_stopped() {
            return Ok(());
        }
        let connection = Connection::session().await?;
        if stop.is_stopped() {
            return Ok(());
        }
        let proxy =
            Proxy::new(&connection, PORTAL_SERVICE, PORTAL_PATH, SETTINGS_INTERFACE).await?;

        // Subscribe before reading so a change between the initial read and watch is not missed.
        let mut signals = proxy
            .receive_signal_with_args(
                "SettingChanged",
                &[(0, APPEARANCE_NAMESPACE), (1, COLOR_SCHEME_KEY)],
            )
            .await?;

        if let Some(initial) = read_portal_color_scheme(&proxy).await
            && tx.send(initial).is_ok()
        {
            waker.wake();
        }

        loop {
            let next = poll_fn(|cx| {
                if stop.is_stopped() {
                    return Poll::Ready(None);
                }
                stop.register(cx.waker());
                if stop.is_stopped() {
                    return Poll::Ready(None);
                }
                Pin::new(&mut signals).poll_next(cx)
            })
            .await;

            let Some(message) = next else {
                break;
            };
            if let Ok((_, _, value)) = message
                .body()
                .deserialize::<(String, String, OwnedVariant)>()
                && let Some(scheme) = decode_single_variant(&value)
            {
                if tx.send(scheme).is_err() {
                    break;
                }
                if !waker.wake() {
                    break;
                }
            }
        }
        Ok(())
    }

    async fn read_portal_color_scheme(proxy: &Proxy<'_>) -> Option<SchemeUpdate> {
        // Portal Settings v2 provides `ReadOne` returning `v(u32)`.
        if let Ok(value) = proxy
            .call::<_, _, OwnedVariant>("ReadOne", &(APPEARANCE_NAMESPACE, COLOR_SCHEME_KEY))
            .await
            && let Some(scheme) = decode_single_variant(&value)
        {
            return Some(scheme);
        }
        // Portal Settings v1 provides `Read` returning `v(v(u32))`.
        let outer = proxy
            .call::<_, _, OwnedVariant>("Read", &(APPEARANCE_NAMESPACE, COLOR_SCHEME_KEY))
            .await
            .ok()?;
        decode_nested_variant(&outer)
    }

    fn decode_single_variant(value: &OwnedVariant) -> Option<SchemeUpdate> {
        u32::try_from(value)
            .ok()
            .map(|code| SchemeUpdate(portal_color_scheme(code)))
    }

    fn decode_nested_variant(value: &OwnedVariant) -> Option<SchemeUpdate> {
        match &**value {
            Variant::U32(code) => Some(SchemeUpdate(portal_color_scheme(*code))),
            Variant::Variant(inner) => match inner.as_ref() {
                Variant::U32(code) => Some(SchemeUpdate(portal_color_scheme(*code))),
                _ => None,
            },
            _ => None,
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::services::ColorScheme;

        #[test]
        fn decodes_both_read_one_and_nested_read_variants() {
            let single = OwnedVariant::from(1u32);
            assert_eq!(
                decode_single_variant(&single),
                Some(SchemeUpdate(Some(ColorScheme::Dark)))
            );

            let nested = OwnedVariant::try_from(Variant::Variant(Box::new(Variant::U32(2))))
                .expect("nested u32 variant");
            assert_eq!(
                decode_nested_variant(&nested),
                Some(SchemeUpdate(Some(ColorScheme::Light)))
            );

            let wrong_type = OwnedVariant::try_from(Variant::from("dark")).expect("string variant");
            assert_eq!(decode_nested_variant(&wrong_type), None);
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) use portal::ColorSchemeWatcher;

#[cfg(not(all(unix, not(target_os = "macos"))))]
pub(crate) struct ColorSchemeWatcher;

#[cfg(not(all(unix, not(target_os = "macos"))))]
impl ColorSchemeWatcher {
    pub(crate) fn start(_waker: crate::host::Waker) -> Self {
        Self
    }

    #[allow(clippy::unused_self)]
    pub(crate) fn poll_latest(&self) -> Option<SchemeUpdate> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portal_values_map_to_expected_color_schemes() {
        assert_eq!(portal_color_scheme(0), None);
        assert_eq!(portal_color_scheme(1), Some(ColorScheme::Dark));
        assert_eq!(portal_color_scheme(2), Some(ColorScheme::Light));
        assert_eq!(portal_color_scheme(99), None);
    }
}
