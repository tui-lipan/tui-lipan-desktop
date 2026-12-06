#![allow(unsafe_code)]

use objc2::rc::Retained;
use objc2::{AnyThread, sel};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua,
    NSApplication, NSColor, NSImage, NSTitlebarSeparatorStyle, NSView, NSWindow, NSWindowButton,
};
use objc2_foundation::{MainThreadMarker, NSData};
use winit::platform::macos::WindowAttributesExtMacOS;
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{Window, WindowAttributes};

use super::MacosTitlebar;

pub(super) fn attributes(attributes: WindowAttributes, style: MacosTitlebar) -> WindowAttributes {
    if style == MacosTitlebar::Themed {
        attributes
            .with_fullsize_content_view(true)
            .with_titlebar_transparent(true)
    } else {
        attributes
    }
}

fn appkit_window(window: &Window) -> Option<Retained<NSWindow>> {
    let _main_thread = MainThreadMarker::new()?;
    let handle = window.window_handle().ok()?;
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return None;
    };
    // SAFETY: Winit owns this live NSView for the lifetime of the borrowed window handle. We are
    // on the main thread and retain the view's window before returning.
    let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    view.window()
}

pub(super) fn install_icon(encoded: &[u8]) {
    let Some(main_thread) = MainThreadMarker::new() else {
        return;
    };
    let data = NSData::with_bytes(encoded);
    if let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) {
        // SAFETY: AppKit copies or retains this complete NSImage on the main thread.
        unsafe {
            NSApplication::sharedApplication(main_thread).setApplicationIconImage(Some(&image));
        }
    }
}

pub(super) fn setup_window(window: &Window) {
    use objc2::runtime::NSObjectProtocol;
    if let Some(window) = appkit_window(window)
        && window.respondsToSelector(sel!(setTitlebarSeparatorStyle:))
    {
        window.setTitlebarSeparatorStyle(NSTitlebarSeparatorStyle::None);
    }
}

pub(super) fn insets(window: &Window, scale: f64) -> [u32; 4] {
    let top = appkit_window(window).map_or(0.0, |window| {
        let height = window
            .contentView()
            .map_or(0.0, |view| view.bounds().size.height);
        let layout = window.contentLayoutRect();
        // contentLayoutRect is in window coordinates; only the gap above its top is reserved.
        (height - layout.origin.y - layout.size.height).max(0.0)
    });
    let edge = pixels(8.0, scale);
    [edge, pixels(top, scale), edge, edge]
}

#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn pixels(points: f64, scale: f64) -> u32 {
    (points * scale).ceil().clamp(0.0, f64::from(u32::MAX)) as u32
}

pub(super) fn set_background(window: &Window, background: [u8; 3], dark: bool, transparent: bool) {
    let Some(window) = appkit_window(window) else {
        return;
    };
    window.setOpaque(!transparent);
    let color = match super::macos_window_background(background, transparent) {
        Some([r, g, b, a]) => NSColor::colorWithSRGBRed_green_blue_alpha(r, g, b, a),
        None => NSColor::clearColor(),
    };
    window.setBackgroundColor(Some(&color));
    // Style the native title-bar view containing the buttons and title. Keep the NSWindow's
    // effective appearance inherited so Winit can still observe system light/dark changes.
    if let Some(titlebar) = window
        .standardWindowButton(NSWindowButton::CloseButton)
        // SAFETY: the retained window owns the button's view hierarchy on this thread.
        .and_then(|button| unsafe { button.superview() })
    {
        // SAFETY: these exported names are immutable AppKit strings on the main thread.
        let name = unsafe {
            if dark {
                NSAppearanceNameDarkAqua
            } else {
                NSAppearanceNameAqua
            }
        };
        if let Some(appearance) = NSAppearance::appearanceNamed(name) {
            titlebar.setAppearance(Some(&appearance));
        }
    }
}
