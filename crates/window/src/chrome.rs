#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

use winit::{window::Window, window::WindowAttributes};

use crate::WindowIcon;

/// Native title bar style on macOS.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MacosTitlebar {
    /// Extend the app background under the native title and controls.
    #[default]
    Themed,
    /// Use the system's separate title bar.
    Native,
}

pub(crate) fn attributes(
    attributes: WindowAttributes,
    titlebar: MacosTitlebar,
    icon: Option<&WindowIcon>,
) -> WindowAttributes {
    let attributes = attributes.with_window_icon(icon.map(|icon| icon.native.clone()));
    #[cfg(target_os = "macos")]
    let attributes = macos::attributes(attributes, titlebar);
    #[cfg(not(target_os = "macos"))]
    let _ = titlebar;
    #[cfg(windows)]
    let attributes = {
        use winit::platform::windows::WindowAttributesExtWindows;
        // `window::dnd` registers its own OLE drop target, which takes files too.
        attributes
            .with_taskbar_icon(icon.map(|icon| icon.large.clone()))
            .with_drag_and_drop(false)
    };
    attributes
}

/// The sides of Windows' small and large icons, in pixels at the system scale.
#[cfg(windows)]
pub(crate) fn icon_sides() -> (u32, u32) {
    windows::icon_sides()
}

pub(crate) fn install_icon(icon: Option<&WindowIcon>) {
    #[cfg(target_os = "macos")]
    if let Some(icon) = icon {
        macos::install_icon(&icon.encoded);
    }
    #[cfg(not(target_os = "macos"))]
    let _ = icon;
}

pub(crate) fn setup_window(window: &Window, titlebar: MacosTitlebar) {
    #[cfg(target_os = "macos")]
    if titlebar == MacosTitlebar::Themed {
        macos::setup_window(window);
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (window, titlebar);
}

/// Left, top, right and bottom space reserved for native chrome, in physical pixels.
pub(crate) fn insets(window: &Window, titlebar: MacosTitlebar, scale: f64) -> [u32; 4] {
    #[cfg(target_os = "macos")]
    if titlebar == MacosTitlebar::Themed {
        return macos::insets(window, scale);
    }
    let _ = (window, titlebar, scale);
    [0; 4]
}

pub(crate) fn update(
    window: &Window,
    titlebar: MacosTitlebar,
    background: [u8; 3],
    transparent: bool,
) {
    #[cfg(target_os = "macos")]
    if titlebar == MacosTitlebar::Themed {
        macos::set_background(window, background, dark_background(background), transparent);
    }
    #[cfg(windows)]
    windows::set_caption(window, background, dark_background(background));
    #[cfg(not(target_os = "macos"))]
    let _ = (titlebar, transparent);
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if window
            .window_handle()
            .is_ok_and(|handle| matches!(handle.as_raw(), RawWindowHandle::Wayland(_)))
        {
            window.set_theme(Some(if dark_background(background) {
                winit::window::Theme::Dark
            } else {
                winit::window::Theme::Light
            }));
        }
    }
    #[cfg(not(any(unix, windows)))]
    let _ = (window, background);
}

/// Resolved sRGB RGBA backing color for the native macOS window behind the Metal surface.
///
/// Returns `None` for transparent windows so the caller installs `NSColor::clearColor()` and lets
/// the translucent Metal surface control exact opacity without double-blending against `AppKit`'s
/// window background.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) fn macos_window_background([r, g, b]: [u8; 3], transparent: bool) -> Option<[f64; 4]> {
    if transparent {
        None
    } else {
        Some([
            f64::from(r) / 255.0,
            f64::from(g) / 255.0,
            f64::from(b) / 255.0,
            1.0,
        ])
    }
}

/// Compare contrast against black and white using relative sRGB luminance.
#[cfg(any(unix, windows))]
fn dark_background([r, g, b]: [u8; 3]) -> bool {
    let linear = |channel: u8| {
        let c = f64::from(channel) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b) < 0.179
}

#[cfg(test)]
mod tests {
    use super::macos_window_background;

    #[test]
    fn macos_window_background_is_opaque_when_not_transparent() {
        let rgba = macos_window_background([0, 128, 255], false).expect("opaque background");
        assert!(rgba[0].abs() < 1e-12);
        assert!((rgba[1] - 128.0 / 255.0).abs() < 1e-12);
        assert!((rgba[2] - 1.0).abs() < 1e-12);
        assert!((rgba[3] - 1.0).abs() < 1e-12);
    }

    #[test]
    fn macos_window_background_is_clear_when_transparent() {
        assert!(macos_window_background([30, 40, 50], true).is_none());
    }
}
