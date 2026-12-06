use crate::services::ColorScheme;

/// A decoded XDG Desktop Portal `color-scheme` update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SchemeUpdate(pub(crate) Option<ColorScheme>);

/// Latest XDG Desktop Portal settings drained from the background watcher.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct PortalUpdates {
    pub(crate) color_scheme: Option<SchemeUpdate>,
    pub(crate) text_scale: Option<f64>,
}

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

/// Translates the XDG Desktop Portal `org.gnome.desktop.interface` `text-scaling-factor` value.
///
/// Rejects non-finite and non-positive values and clamps valid multipliers to `[0.5, 4.0]`.
#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
pub(crate) fn portal_text_scale(value: f64) -> Option<f64> {
    (value.is_finite() && value > 0.0).then(|| value.clamp(0.5, 4.0))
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

    use super::{PortalUpdates, SchemeUpdate, portal_color_scheme, portal_text_scale};
    use crate::host::Waker;

    const PORTAL_SERVICE: &str = "org.freedesktop.portal.Desktop";
    const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
    const SETTINGS_INTERFACE: &str = "org.freedesktop.portal.Settings";
    const APPEARANCE_NAMESPACE: &str = "org.freedesktop.appearance";
    const COLOR_SCHEME_KEY: &str = "color-scheme";
    const GNOME_INTERFACE_NAMESPACE: &str = "org.gnome.desktop.interface";
    const TEXT_SCALING_FACTOR_KEY: &str = "text-scaling-factor";

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum PortalUpdate {
        ColorScheme(SchemeUpdate),
        TextScale(f64),
    }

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
        rx: mpsc::Receiver<PortalUpdate>,
        stop: Arc<StopSignal>,
        thread: Option<JoinHandle<()>>,
    }

    impl ColorSchemeWatcher {
        pub(crate) fn start(waker: Waker) -> Self {
            let (tx, rx) = mpsc::channel();
            let stop = Arc::new(StopSignal::new());
            let stop_thread = Arc::clone(&stop);
            let thread = thread::Builder::new()
                .name(String::from("portal-settings-watcher"))
                .spawn(move || {
                    let _ = zbus::block_on(watch_portal(tx, waker, stop_thread));
                })
                .ok();
            Self { rx, stop, thread }
        }

        /// Drains all pending updates from the portal and returns the latest value for each key.
        pub(crate) fn poll_updates(&self) -> PortalUpdates {
            let mut updates = PortalUpdates::default();
            while let Ok(update) = self.rx.try_recv() {
                match update {
                    PortalUpdate::ColorScheme(scheme) => updates.color_scheme = Some(scheme),
                    PortalUpdate::TextScale(scale) => updates.text_scale = Some(scale),
                }
            }
            updates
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
        tx: mpsc::Sender<PortalUpdate>,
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
        let mut signals = proxy.receive_signal("SettingChanged").await?;

        let mut woke = false;
        if let Some(initial) = read_portal_color_scheme(&proxy).await
            && tx.send(initial).is_ok()
        {
            woke = true;
        }
        if !stop.is_stopped()
            && let Some(initial) = read_portal_text_scale(&proxy).await
            && tx.send(initial).is_ok()
        {
            woke = true;
        }
        if woke && !waker.wake() {
            return Ok(());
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
            if let Ok((namespace, key, value)) = message
                .body()
                .deserialize::<(String, String, OwnedVariant)>()
                && let Some(update) = decode_setting_changed(&namespace, &key, &value)
            {
                if tx.send(update).is_err() {
                    break;
                }
                if !waker.wake() {
                    break;
                }
            }
        }
        Ok(())
    }

    fn decode_setting_changed(
        namespace: &str,
        key: &str,
        value: &OwnedVariant,
    ) -> Option<PortalUpdate> {
        match (namespace, key) {
            (APPEARANCE_NAMESPACE, COLOR_SCHEME_KEY) => decode_color_scheme_single(value),
            (GNOME_INTERFACE_NAMESPACE, TEXT_SCALING_FACTOR_KEY) => decode_text_scale_single(value),
            _ => None,
        }
    }

    async fn read_portal_color_scheme(proxy: &Proxy<'_>) -> Option<PortalUpdate> {
        // Portal Settings v2 provides `ReadOne` returning `v(u32)`.
        if let Ok(value) = proxy
            .call::<_, _, OwnedVariant>("ReadOne", &(APPEARANCE_NAMESPACE, COLOR_SCHEME_KEY))
            .await
            && let Some(scheme) = decode_color_scheme_single(&value)
        {
            return Some(scheme);
        }
        // Portal Settings v1 provides `Read` returning `v(v(u32))`.
        let outer = proxy
            .call::<_, _, OwnedVariant>("Read", &(APPEARANCE_NAMESPACE, COLOR_SCHEME_KEY))
            .await
            .ok()?;
        decode_color_scheme_nested(&outer)
    }

    async fn read_portal_text_scale(proxy: &Proxy<'_>) -> Option<PortalUpdate> {
        // Portal Settings v2 provides `ReadOne` returning `v(f64)`.
        if let Ok(value) = proxy
            .call::<_, _, OwnedVariant>(
                "ReadOne",
                &(GNOME_INTERFACE_NAMESPACE, TEXT_SCALING_FACTOR_KEY),
            )
            .await
            && let Some(scale) = decode_text_scale_single(&value)
        {
            return Some(scale);
        }
        // Portal Settings v1 provides `Read` returning `v(v(f64))`.
        let outer = proxy
            .call::<_, _, OwnedVariant>(
                "Read",
                &(GNOME_INTERFACE_NAMESPACE, TEXT_SCALING_FACTOR_KEY),
            )
            .await
            .ok()?;
        decode_text_scale_nested(&outer)
    }

    fn decode_color_scheme_single(value: &OwnedVariant) -> Option<PortalUpdate> {
        u32::try_from(value)
            .ok()
            .map(|code| PortalUpdate::ColorScheme(SchemeUpdate(portal_color_scheme(code))))
    }

    fn decode_color_scheme_nested(value: &OwnedVariant) -> Option<PortalUpdate> {
        match &**value {
            Variant::U32(code) => Some(PortalUpdate::ColorScheme(SchemeUpdate(
                portal_color_scheme(*code),
            ))),
            Variant::Variant(inner) => match inner.as_ref() {
                Variant::U32(code) => Some(PortalUpdate::ColorScheme(SchemeUpdate(
                    portal_color_scheme(*code),
                ))),
                _ => None,
            },
            _ => None,
        }
    }

    fn decode_text_scale_single(value: &OwnedVariant) -> Option<PortalUpdate> {
        f64::try_from(value)
            .ok()
            .and_then(portal_text_scale)
            .map(PortalUpdate::TextScale)
    }

    fn decode_text_scale_nested(value: &OwnedVariant) -> Option<PortalUpdate> {
        match &**value {
            Variant::F64(scale) => portal_text_scale(*scale).map(PortalUpdate::TextScale),
            Variant::Variant(inner) => match inner.as_ref() {
                Variant::F64(scale) => portal_text_scale(*scale).map(PortalUpdate::TextScale),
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
                decode_color_scheme_single(&single),
                Some(PortalUpdate::ColorScheme(SchemeUpdate(Some(
                    ColorScheme::Dark
                ))))
            );

            let nested = OwnedVariant::try_from(Variant::Variant(Box::new(Variant::U32(2))))
                .expect("nested u32 variant");
            assert_eq!(
                decode_color_scheme_nested(&nested),
                Some(PortalUpdate::ColorScheme(SchemeUpdate(Some(
                    ColorScheme::Light
                ))))
            );

            let wrong_type = OwnedVariant::try_from(Variant::from("dark")).expect("string variant");
            assert_eq!(decode_color_scheme_nested(&wrong_type), None);
        }

        #[test]
        fn decodes_text_scale_single_and_nested_variants() {
            let single = OwnedVariant::from(1.1818_f64);
            assert_eq!(
                decode_text_scale_single(&single),
                Some(PortalUpdate::TextScale(1.1818))
            );
            assert_eq!(
                decode_setting_changed(GNOME_INTERFACE_NAMESPACE, TEXT_SCALING_FACTOR_KEY, &single),
                Some(PortalUpdate::TextScale(1.1818))
            );
            assert_eq!(
                decode_setting_changed(GNOME_INTERFACE_NAMESPACE, "font-name", &single),
                None
            );

            let nested = OwnedVariant::try_from(Variant::Variant(Box::new(Variant::F64(1.25_f64))))
                .expect("nested f64 variant");
            assert_eq!(
                decode_text_scale_nested(&nested),
                Some(PortalUpdate::TextScale(1.25))
            );

            let clamped_low = OwnedVariant::from(0.1_f64);
            assert_eq!(
                decode_text_scale_single(&clamped_low),
                Some(PortalUpdate::TextScale(0.5))
            );
            let clamped_high =
                OwnedVariant::try_from(Variant::Variant(Box::new(Variant::F64(10.0_f64))))
                    .expect("nested high f64 variant");
            assert_eq!(
                decode_text_scale_nested(&clamped_high),
                Some(PortalUpdate::TextScale(4.0))
            );

            let zero = OwnedVariant::from(0.0_f64);
            assert_eq!(decode_text_scale_single(&zero), None);
            assert_eq!(decode_text_scale_nested(&zero), None);

            let nan = OwnedVariant::from(f64::NAN);
            assert_eq!(decode_text_scale_single(&nan), None);
            assert_eq!(decode_text_scale_nested(&nan), None);

            let wrong_str = OwnedVariant::try_from(Variant::from("1.2")).expect("string variant");
            assert_eq!(decode_text_scale_single(&wrong_str), None);
            assert_eq!(decode_text_scale_nested(&wrong_str), None);

            let wrong_u32 = OwnedVariant::from(2u32);
            assert_eq!(decode_text_scale_single(&wrong_u32), None);
            assert_eq!(decode_text_scale_nested(&wrong_u32), None);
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
    pub(crate) fn poll_updates(&self) -> PortalUpdates {
        PortalUpdates::default()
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

    #[test]
    fn portal_text_scale_validates_and_clamps() {
        assert_eq!(portal_text_scale(1.1818), Some(1.1818));
        assert_eq!(portal_text_scale(1.0), Some(1.0));
        assert_eq!(portal_text_scale(0.5), Some(0.5));
        assert_eq!(portal_text_scale(4.0), Some(4.0));
        assert_eq!(portal_text_scale(0.1), Some(0.5));
        assert_eq!(portal_text_scale(8.0), Some(4.0));
        assert_eq!(portal_text_scale(0.0), None);
        assert_eq!(portal_text_scale(-1.0), None);
        assert_eq!(portal_text_scale(f64::NAN), None);
        assert_eq!(portal_text_scale(f64::INFINITY), None);
        assert_eq!(portal_text_scale(f64::NEG_INFINITY), None);
    }
}
