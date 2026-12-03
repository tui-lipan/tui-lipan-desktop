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
        attributes.with_taskbar_icon(icon.map(|icon| icon.native.clone()))
    };
    attributes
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

pub(crate) fn update(window: &Window, titlebar: MacosTitlebar, background: [u8; 3]) {
    #[cfg(target_os = "macos")]
    if titlebar == MacosTitlebar::Themed {
        macos::set_background(window, background, dark_background(background));
    }
    #[cfg(windows)]
    windows::set_caption(window, background, dark_background(background));
    #[cfg(not(target_os = "macos"))]
    let _ = titlebar;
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
